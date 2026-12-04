//! Apply A1 from previously verified component bytes, without network access.
use super::{launch_options, plan, render_config, COMPONENTS, CONFIG};
use crate::{
    journal, model, optiscaler::InstallResult, profile, providers, steam::Game,
    steamconfig::SteamState,
};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

/// A component and the digest observed by the caller's integrity check.
/// A receipt digest detects later changes; it is not a publisher signature.
pub struct VerifiedComponent<'a> {
    pub key: &'a str,
    pub path: &'a Path,
    pub sha256: &'a str,
    pub publisher_verified: bool,
}

/// The Steam observation must come from the approved plan. The journal writer
/// rechecks the current options and running clients before editing the VDF.
pub fn install_local(
    state: &Path,
    game: &Game,
    steam: Option<(&Path, &SteamState)>,
    components: &[VerifiedComponent<'_>],
    candidates: &[model::Candidate],
    progress: impl FnMut(&str),
) -> Result<InstallResult, journal::InstallError> {
    install_with_model_size(
        state,
        game,
        steam,
        components,
        candidates,
        progress,
        model::TESTED_SIZE,
    )
}

fn install_with_model_size(
    state: &Path,
    game: &Game,
    steam: Option<(&Path, &SteamState)>,
    components: &[VerifiedComponent<'_>],
    candidates: &[model::Candidate],
    mut progress: impl FnMut(&str),
    model_size: u64,
) -> Result<InstallResult, journal::InstallError> {
    let begin = journal::InstallError::Begin;
    let refuse = |message: &str| begin(io::Error::other(message.to_owned()));
    if game.source == "steam" {
        let (_, observed) =
            steam.ok_or_else(|| refuse("A1 requires readable Steam launch options"))?;
        if observed.running() || observed.config.is_none() || observed.config_error.is_some() {
            return Err(refuse(
                "A1 requires Steam to be stopped and launch options to be readable",
            ));
        }
    } else if steam.is_some() {
        return Err(refuse("Steam launch options require a Steam game"));
    }
    let preview = || {
        plan(
            game,
            Ok(candidates),
            steam.map(|(_, s)| s).ok_or("not a Steam game"),
            false,
        )
    };
    let route = preview();
    if !route.viable() {
        return Err(refuse("A1 preflight blocked installation"));
    }
    let root = game.install_dir.canonicalize().map_err(begin)?;
    let launch = game
        .launch_exe
        .as_ref()
        .and_then(|p| p.strip_prefix(&game.install_dir).ok())
        .filter(|p| {
            !p.as_os_str().is_empty()
                && p.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
        })
        .map(|p| root.join(p))
        .ok_or_else(|| refuse("invalid game executable path"))?;
    let dir = launch.parent().expect("scoped executable");
    let chosen =
        model::best(candidates).ok_or_else(|| refuse("no usable nvngx_dlssnr.dll found"))?;
    let digest = chosen
        .sha256
        .as_deref()
        .ok_or_else(|| refuse("model has no verified fingerprint"))?;
    let model_file = model::verified_copy(chosen, digest, model_size).map_err(begin)?;
    if components.len() != COMPONENTS.len() {
        return Err(refuse("A1 requires exactly three verified components"));
    }
    let catalog = providers::pinned();
    let mut staged = vec![];
    let mut verified = vec![];
    let mut warnings = vec![];
    let mut versions = serde_json::Map::new();
    for (key, _) in COMPONENTS {
        let component = components
            .iter()
            .find(|c| c.key == key)
            .ok_or_else(|| refuse("required A1 component is missing"))?;
        let (_, pinned) = catalog
            .iter()
            .find(|(id, _)| *id == key)
            .expect("A1 catalogue entry");
        let size = pinned.size.expect("pinned A1 size");
        let mut copy = tempfile::NamedTempFile::new().map_err(begin)?;
        io::copy(
            &mut File::open(component.path).map_err(begin)?.take(size + 1),
            &mut copy,
        )
        .map_err(begin)?;
        if providers::hash_file(copy.path()).map_err(begin)? != (size, component.sha256.to_owned())
        {
            return Err(refuse(&format!(
                "{} changed since verification",
                pinned.name
            )));
        }
        if component.publisher_verified {
            verified.push(format!("{} matches the publisher SHA-256", pinned.name));
        } else {
            warnings.push(format!(
                "{}: size-only; no upstream or pinned SHA-256 verified",
                pinned.name
            ));
        }
        staged.push((dir.join(&pinned.filename), copy, &pinned.name));
        versions.insert(key.into(), json!(pinned.version));
    }
    let model_target = dir.join(model::NAME);
    let cfg = dir.join(CONFIG);
    let synth = game.native_dlss.is_empty();
    let options = launch_options(game, false).0;
    let verdict = match chosen.verdict {
        model::Verdict::Tested => {
            verified.push(format!("{} is the measured-stable build", model::NAME));
            "tested"
        }
        _ => {
            warnings.push(format!("{} is not the measured-stable build", model::NAME));
            "untested"
        }
    };
    let key = format!("steam-{}", game.appid);
    let (notes, journal_id) =
        journal::install(state, &root, &key, "a1", steam.map(|(p, _)| p), |writer| {
            let mut sources = vec![launch.as_path(), model_file.path()];
            sources.extend(staged.iter().map(|(_, file, _)| file.path()));
            let mut destinations = vec![launch.as_path(), model_target.as_path(), cfg.as_path()];
            destinations.extend(staged.iter().map(|(dest, _, _)| dest.as_path()));
            writer.preflight_files(&sources, &destinations)?;
            if !preview().viable() {
                return Err(io::Error::other("A1 preflight changed before installation"));
            }
            let same_model = chosen.path.canonicalize()? == model_target
                && model_target.symlink_metadata()?.is_file();
            if same_model
                && providers::hash_file(&model_target)? != (chosen.size, digest.to_owned())
            {
                return Err(io::Error::other(
                    "model beside executable changed since discovery",
                ));
            }
            let mut notes = vec![];
            if let Some((root, observed)) = steam {
                writer.write_approved_steam_launch_options(
                    root,
                    observed.config.as_deref().expect("readable configuration"),
                    observed.current.as_deref(),
                    &options,
                )?;
                notes.push(format!(
                    "launch options before this install: {}",
                    observed.current.as_deref().unwrap_or("(none set)")
                ));
            }
            for (dest, src, name) in &staged {
                progress(name);
                writer.replace(dest, src.reopen()?, name, false)?;
            }
            writer.replace(
                &cfg,
                render_config(synth, false).as_bytes(),
                "nvfku generated",
                false,
            )?;
            if same_model {
                notes.push(format!(
                    "{} already beside the executable; left unchanged",
                    model::NAME
                ));
            } else {
                writer.replace(&model_target, model_file.reopen()?, "NVIDIA model", false)?;
            }
            let mut profile = profile::read(state, &key, "a1")?;
            if let Value::Object(fields) = json!({
                "installed_at": writer.created_at(), "journal_id": writer.id(), "exe_dir": dir,
                "model_source": chosen.path, "model_sha256": digest, "model_verdict": verdict,
                "synth": synth, "components": versions,
            }) {
                profile.extend(fields);
            }
            notes.push(format!(
                "state written to {}",
                writer.write_profile(profile)?.display()
            ));
            Ok(notes)
        })?;
    Ok(InstallResult {
        route: "a1",
        game: game.name.clone(),
        game_dir: game.install_dir.clone(),
        journal_id,
        notes,
        warnings,
        verified,
        manual_steps: route.manual_steps,
        launch_options: options,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn refuses_changed_component_then_installs_and_rolls_back_a1() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let dir = temp.path().join("game");
        fs::create_dir(&dir).unwrap();
        let exe = dir.join("Game.exe");
        fs::write(&exe, b"fixture executable").unwrap();
        fs::write(dir.join(CONFIG), b"original config").unwrap();
        let game = Game {
            appid: "folder-fixture".into(),
            name: "Fixture".into(),
            source: "folder",
            install_dir: dir.clone(),
            launch_exe: Some(exe),
            bitness: Some(64),
            rendering_api: Some("DirectX 12"),
            ..Game::default()
        };
        let model_path = temp.path().join(model::NAME);
        fs::write(&model_path, b"synthetic model").unwrap();
        let (size, sha256) = providers::hash_file(&model_path).unwrap();
        let candidates = [model::Candidate {
            path: model_path,
            size,
            sha256: Some(sha256),
            verdict: model::Verdict::Untested,
            inside_game: false,
        }];
        let fixtures: Vec<_> = providers::pinned()
            .into_iter()
            .filter_map(|(key, c)| {
                let bytes = vec![3u8; c.size? as usize];
                let path = temp.path().join(&c.filename);
                fs::write(&path, &bytes).unwrap();
                let digest = providers::hash_file(&path).unwrap().1;
                Some((key, c.filename, path, digest, bytes))
            })
            .collect();
        let sources: Vec<_> = fixtures
            .iter()
            .map(|(key, _, path, sha256, _)| VerifiedComponent {
                key,
                path,
                sha256,
                publisher_verified: false,
            })
            .collect();
        let install =
            || install_with_model_size(&state, &game, None, &sources, &candidates, |_| {}, size);
        let (_, _, path, _, bytes) = &fixtures[0];
        fs::write(path, vec![4u8; bytes.len()]).unwrap();
        assert!(install()
            .unwrap_err()
            .to_string()
            .contains("changed since verification"));
        assert!(!state.join("backups").exists());
        assert_eq!(fs::read(dir.join(CONFIG)).unwrap(), b"original config");
        fs::write(path, bytes).unwrap();
        let result = install().unwrap();
        assert_eq!(result.route, "a1");
        assert_eq!(result.warnings.len(), 4);
        for (_, name, _, _, bytes) in &fixtures {
            assert_eq!(fs::read(dir.join(name)).unwrap(), *bytes);
        }
        assert!(fs::read_to_string(dir.join(CONFIG))
            .unwrap()
            .contains("unwrap=0\nsynth=1"));
        assert_eq!(fs::read(dir.join(model::NAME)).unwrap(), b"synthetic model");
        let profile = state.join("profiles/steam-folder-fixture/a1.json");
        assert!(profile.is_file());
        journal::rollback(&state, &result.journal_id, None).unwrap();
        assert_eq!(fs::read(dir.join(CONFIG)).unwrap(), b"original config");
        assert!(!profile.exists());
        assert!(!dir.join(model::NAME).exists());
        assert!(fixtures
            .iter()
            .all(|(_, name, _, _, _)| !dir.join(name).exists()));
    }
}
