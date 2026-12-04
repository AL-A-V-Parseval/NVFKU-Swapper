//! Steam-only cover lookup and bounded, atomic caching.
use clap::{Args, ValueEnum};
use nvfku::{library, steam::Game, transport::Http};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    process::ExitCode,
};

const POSTER: &str = "library_600x900";
const HERO: &str = "library_hero";
const HEADER: &str = "header";
const MAX_IMAGE: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, ValueEnum)]
enum Kind {
    Poster,
    Hero,
    Header,
}

#[derive(Args)]
pub(crate) struct Options {
    game: Option<String>,
    #[arg(long, default_value = "schinese")]
    art_language: String,
    #[arg(long, value_enum, default_value = "poster")]
    kind: Kind,
    #[arg(long)]
    force: bool,
    #[arg(long)]
    cached_only: bool,
}

#[derive(Clone, Copy)]
struct Variant {
    family: &'static str,
    suffix: &'static str,
    scale: &'static str,
}

impl Variant {
    fn filename(self) -> String {
        format!("{}{}{}.jpg", self.family, self.suffix, self.scale)
    }
    fn target(self, directory: &Path, appid: &str) -> PathBuf {
        directory.join(format!("{appid}-{}", self.filename()))
    }
}

fn variants(kind: Kind, language: &str) -> Vec<Variant> {
    let families = match kind {
        Kind::Poster => [POSTER, HERO, HEADER],
        Kind::Hero => [HERO, HEADER, POSTER],
        Kind::Header => [HEADER, POSTER, HERO],
    };
    let suffixes: &[_] = match language {
        "schinese" => &["_schinese", ""],
        "tchinese" => &["_tchinese", ""],
        _ => &[""],
    };
    let mut variants = vec![];
    for family in families {
        for &suffix in suffixes {
            for scale in ["_2x", ""] {
                variants.push(Variant {
                    family,
                    suffix,
                    scale,
                });
            }
        }
    }
    variants
}

fn usable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() != 0)
}

fn steam_app(game: &Game) -> bool {
    game.source == "steam"
        && !game.appid.is_empty()
        && game.appid.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Serialize)]
struct Cover<'a> {
    appid: &'a str,
    name: &'a str,
    path: Option<PathBuf>,
    source: &'static str,
    family: Option<&'static str>,
    localised: bool,
}

fn cache_image(destination: &Path, body: impl Read) -> io::Result<()> {
    let mut staged =
        tempfile::NamedTempFile::new_in(destination.parent().expect("artwork cache parent"))?;
    let bytes = io::copy(&mut body.take(MAX_IMAGE + 1), &mut staged)?;
    if bytes == 0 || bytes > MAX_IMAGE {
        return Err(io::Error::other(
            "artwork response is empty or exceeds size limit",
        ));
    }
    staged.persist(destination)?;
    Ok(())
}

fn cover<'a, R: Read>(
    directory: &Path,
    steam: Option<&Path>,
    game: &'a Game,
    variants: &[Variant],
    force: bool,
    mut fetch: impl FnMut(&str) -> io::Result<R>,
) -> Cover<'a> {
    let make = |path, source, variant: Option<Variant>| Cover {
        appid: &game.appid,
        name: &game.name,
        path,
        source,
        family: variant.map(|v| v.family),
        localised: variant.is_some_and(|v| !v.suffix.is_empty()),
    };
    let none = || make(None, "none", None);
    if !steam_app(game) {
        return none();
    }
    if !force {
        for &variant in variants {
            let path = variant.target(directory, &game.appid);
            if usable(&path) {
                return make(Some(path), "cdn", Some(variant));
            }
        }
        if let Some(steam) = steam {
            let cache = steam.join("appcache/librarycache");
            for dir in [cache.join(&game.appid), cache] {
                for &variant in variants {
                    let source = dir.join(variant.filename());
                    if !usable(&source) {
                        continue;
                    }
                    // Keep the legacy cache filename for Steam-local copies.
                    let target = Variant {
                        scale: "",
                        ..variant
                    }
                    .target(directory, &game.appid);
                    let path = if File::open(&source)
                        .and_then(|body| cache_image(&target, body))
                        .is_ok()
                    {
                        target
                    } else {
                        source
                    };
                    return make(Some(path), "cache", Some(variant));
                }
            }
        }
    }
    for &variant in variants {
        let path = variant.target(directory, &game.appid);
        let url = format!(
            "https://cdn.cloudflare.steamstatic.com/steam/apps/{}/{}",
            game.appid,
            variant.filename()
        );
        if fetch(&url)
            .and_then(|body| cache_image(&path, body))
            .is_ok()
        {
            return make(Some(path), "cdn", Some(variant));
        }
    }
    none()
}

fn indexed_cover(index: &Value, appid: &str) -> Option<PathBuf> {
    let path = PathBuf::from(index.get(appid)?.get("path")?.as_str()?);
    path.is_file().then_some(path)
}

pub(crate) fn run(
    state: &Path,
    home: &Path,
    steam: Option<&Path>,
    json_output: bool,
    options: Options,
) -> io::Result<ExitCode> {
    let mut games = library::scan(steam, state, home);
    if let Some(selector) = options.game {
        let needle = selector.to_lowercase();
        let matched = games
            .iter()
            .position(|g| g.appid == selector || format!("steam-{}", g.appid) == selector)
            .or_else(|| {
                games
                    .iter()
                    .position(|g| g.name.to_lowercase().contains(&needle))
            });
        if let Some(index) = matched {
            games = vec![games.swap_remove(index)];
        } else {
            let message = format!("no game matching {selector:?}");
            if json_output {
                println!("{}", json!({"ok": false, "error": message}));
            } else {
                eprintln!("{message}");
            }
            return Ok(ExitCode::from(1));
        }
    }
    let directory = state.join("artwork");
    fs::create_dir_all(&directory)?;
    if !directory.symlink_metadata()?.is_dir() {
        return Err(io::Error::other(
            "artwork directory is not a regular directory",
        ));
    }
    let variants = variants(options.kind, &options.art_language);
    if options.cached_only {
        let index: Value = File::open(directory.join("index.json"))
            .ok()
            .and_then(|f| serde_json::from_reader(f.take(8 * 1024 * 1024)).ok())
            .unwrap_or(Value::Null);
        let artwork: serde_json::Map<_, _> = games
            .iter()
            .map(|game| {
                let path = indexed_cover(&index, &game.appid).or_else(|| {
                    steam_app(game)
                        .then(|| {
                            variants
                                .iter()
                                .map(|v| v.target(&directory, &game.appid))
                                .find(|p| usable(p))
                        })
                        .flatten()
                });
                (game.appid.clone(), json!(path))
            })
            .collect();
        if json_output {
            println!(
                "{}",
                json!({"ok": true, "directory": directory, "artwork": artwork})
            );
        } else {
            println!(
                "{}/{} games have a cached cover",
                artwork.values().filter(|v| !v.is_null()).count(),
                games.len()
            );
        }
    } else {
        let http = std::cell::OnceCell::new();
        let results: Vec<_> = games
            .iter()
            .map(|game| {
                cover(&directory, steam, game, &variants, options.force, |url| {
                    if !json_output {
                        println!("  fetch {url}");
                    }
                    http.get_or_init(Http::new)
                        .as_ref()
                        .map_err(|err| io::Error::other(err.to_string()))?
                        .artwork(url)
                })
            })
            .collect();
        let found = results.iter().filter(|r| r.path.is_some()).count();
        if json_output {
            println!(
                "{}",
                json!({"ok": true, "directory": directory, "found": found, "total": results.len(), "games": results})
            );
        } else {
            for result in &results {
                println!(
                    "{}: {}",
                    result.name,
                    result
                        .path
                        .as_deref()
                        .map_or_else(|| "no artwork".into(), |p| p.display().to_string())
                );
            }
            println!(
                "\n{found}/{} games have artwork in {}",
                results.len(),
                directory.display()
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_cache_priority_localization_and_force() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("artwork");
        let steam = tmp.path().join("steam");
        let local = steam.join("appcache/librarycache/42");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("library_600x900_schinese_2x.jpg"), b"localized").unwrap();
        fs::write(local.join("library_600x900.jpg"), b"English").unwrap();
        let variants = variants(Kind::Poster, "schinese");
        let mut game = Game {
            appid: "42".into(),
            source: "steam",
            ..Game::default()
        };
        let offline =
            |_: &str| -> io::Result<&'static [u8]> { panic!("unexpected network request") };
        let first = cover(&dir, Some(&steam), &game, &variants, false, offline);
        assert_eq!(first.source, "cache");
        assert!(first.localised);
        let path = first.path.unwrap();
        assert_eq!(path.file_name().unwrap(), "42-library_600x900_schinese.jpg");
        assert_eq!(fs::read(&path).unwrap(), b"localized");
        let second = cover(&dir, Some(&steam), &game, &variants, false, offline);
        assert_eq!(second.source, "cdn");
        assert_eq!(second.path.unwrap(), path);
        let mut urls = vec![];
        let forced = cover(&dir, Some(&steam), &game, &variants, true, |url| {
            urls.push(url.rsplit('/').next().unwrap().to_owned());
            if urls.len() == 3 {
                Ok(&b"downloaded"[..])
            } else {
                Err(io::Error::other("fixture 404"))
            }
        });
        assert_eq!(
            urls,
            [
                "library_600x900_schinese_2x.jpg",
                "library_600x900_schinese.jpg",
                "library_600x900_2x.jpg"
            ]
        );
        assert!(!forced.localised);
        assert_eq!(fs::read(forced.path.unwrap()).unwrap(), b"downloaded");
        game.source = "folder";
        assert_eq!(
            cover(&dir, None, &game, &variants, true, offline).source,
            "none"
        );
    }

    #[test]
    fn incomplete_download_does_not_replace_existing_cover() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("cover.jpg");
        fs::write(&target, b"existing").unwrap();
        let partial = (&b"partial"[..]).chain(io::repeat(0).take(MAX_IMAGE));
        assert!(cache_image(&target, partial).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
    }
}
