//! Conservative anti-cheat preflight. An incomplete scan is not a clean scan.
use crate::steam::Game;
use std::{
    collections::BTreeSet,
    fs, io,
    time::{Duration, Instant},
};

const SIGNATURES: &[(&str, &[&str])] = &[
    (
        "Easy Anti-Cheat",
        &["easyanticheat", "eac_launcher", "start_protected_game"],
    ),
    (
        "BattlEye",
        &["battleye", "beservice", "be_service", "belauncher"],
    ),
    ("Denuvo Anti-Cheat", &["denuvo"]),
    ("Vanguard", &["vgc.exe", "vgk.sys", "riot vanguard"]),
    ("XIGNCODE3", &["xigncode", "x3.xem", "xmag.xem"]),
    (
        "nProtect GameGuard",
        &["gameguard", "npggnt.des", "npgmup.des"],
    ),
    ("PunkBuster", &["punkbuster", "pbsvc", "pnkbstra"]),
    ("FACEIT AC", &["faceit"]),
    ("Ricochet", &["ricochet"]),
    (
        "ACE (Anti-Cheat Expert)",
        &["anticheatexpert", "ace-game", "aceguard"],
    ),
    ("HoYoverse mhyprot", &["mhyprot", "anticheat_report"]),
];
const NAME_HINTS: &[&str] = &[
    "rainbow six",
    "battlefield",
    "war thunder",
    "destiny",
    "apex legends",
    "valorant",
    "call of duty",
    "fortnite",
    "rust",
    "escape from tarkov",
    "dead by daylight",
    "genshin",
    "honkai",
    "arknights",
    "endfield",
    "delta force",
];

#[derive(Debug, PartialEq, Eq)]
pub struct Evidence {
    pub products: Vec<&'static str>,
    /// False on a budget limit, symlinked directory, or inspection failure.
    pub complete: bool,
}

impl Evidence {
    pub fn permits_install(&self) -> bool {
        self.complete && self.products.is_empty()
    }
}

pub fn detect(game: &Game) -> Evidence {
    detect_with_limit(game, 3000, Duration::from_secs(2))
}

fn detect_with_limit(game: &Game, limit: usize, duration: Duration) -> Evidence {
    let mut products = BTreeSet::new();
    if let Some(product) = match game.appid.as_str() {
        "359550" => Some("Rainbow Six Siege (BattlEye + Vanguard-class)"),
        "1517290" => Some("Battlefield 2042 (EA Javelin)"),
        "1238810" => Some("Battlefield V (FairFight/EA)"),
        _ => None,
    } {
        products.insert(product);
    }

    let mut dirs = vec![game.install_dir.clone()];
    let mut complete = true;
    let mut checked = 0;
    let started = Instant::now();
    'walk: while let Some(dir) = dirs.pop() {
        if started.elapsed() >= duration {
            complete = false;
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            complete = false;
            continue;
        };
        for entry in entries {
            if checked == limit || started.elapsed() >= duration {
                complete = false;
                break 'walk;
            }
            checked += 1;
            let Ok(entry) = entry else {
                complete = false;
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_lowercase();
            for &(label, signatures) in SIGNATURES {
                if !products.contains(label) && signatures.iter().any(|s| name.contains(s)) {
                    products.insert(label);
                    break;
                }
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => dirs.push(entry.path()),
                Ok(kind) if kind.is_symlink() => match fs::metadata(entry.path()) {
                    Ok(target) if target.is_dir() => complete = false,
                    Ok(_) => (),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                    Err(_) => complete = false,
                },
                Ok(_) => (),
                Err(_) => complete = false,
            }
        }
    }
    if products.is_empty() {
        let name = game.name.to_lowercase();
        if NAME_HINTS.iter().any(|hint| name.contains(hint)) {
            products.insert("likely online multiplayer title (name heuristic)");
        }
    }
    Evidence {
        products: products.into_iter().collect(),
        complete,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn checks_identifiers_and_case_insensitive_nested_names() {
        let root = tempfile::tempdir().unwrap();
        let mut game = Game {
            install_dir: root.path().into(),
            name: "Demo".into(),
            ..Game::default()
        };
        assert!(detect(&game).permits_install());
        game.name = "RAINBOW Six".into();
        assert_eq!(
            detect(&game).products,
            ["likely online multiplayer title (name heuristic)"]
        );
        game.appid = "359550".into();
        fs::create_dir(root.path().join("bin")).unwrap();
        fs::write(root.path().join("bin/eAc_LaUnChEr.exe"), []).unwrap();
        fs::write(root.path().join("BattlEye.ini"), []).unwrap();
        let evidence = detect(&game);
        assert!(evidence.complete);
        assert_eq!(
            evidence.products,
            [
                "BattlEye",
                "Easy Anti-Cheat",
                "Rainbow Six Siege (BattlEye + Vanguard-class)"
            ]
        );
        assert!(!evidence.permits_install());
    }

    #[test]
    fn failed_or_partial_inventory_cannot_authorize_install() {
        let root = tempfile::tempdir().unwrap();
        let external = tempfile::tempdir().unwrap();
        let mut game = Game {
            install_dir: root.path().into(),
            ..Game::default()
        };
        fs::write(root.path().join("regular-file"), []).unwrap();
        let limited = detect_with_limit(&game, 0, Duration::from_secs(2));
        assert_eq!(
            limited,
            Evidence {
                products: vec![],
                complete: false
            }
        );
        assert!(!limited.permits_install());
        assert!(detect_with_limit(&game, 1, Duration::from_secs(2)).permits_install());
        symlink(external.path(), root.path().join("linked-dir")).unwrap();
        assert!(!detect(&game).permits_install());
        game.install_dir = root.path().join("missing");
        assert!(!detect(&game).permits_install());
    }
}
