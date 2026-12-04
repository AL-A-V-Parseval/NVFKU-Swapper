use super::{resolve_executable, Effects, VERSION};
use crate::{anticheat, bridge, journal, plan::InstallResult, providers, steam::Game};
use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

const FILES: [&str; 4] = [
    bridge::PROXY,
    "ReShade.ini",
    "ReShadePreset.ini",
    "ReShade.log",
];
const LIMIT: u64 = 64 * 1024 * 1024;

fn copy_bounded(src: &Path, dst: &Path) -> io::Result<()> {
    if !src.symlink_metadata()?.is_file() {
        return Err(io::Error::other("ReShade input is not a regular file"));
    }
    let mut target = File::options().write(true).create_new(true).open(dst)?;
    if io::copy(&mut File::open(src)?.take(LIMIT + 1), &mut target)? > LIMIT {
        return Err(io::Error::other("ReShade staging size limit exceeded"));
    }
    Ok(())
}

/// Run the installer against a private copy of the executable and known inputs.
/// Only validated, named outputs are committed; the callback must finish all
/// writes to the stage before returning, and must never target the live tree.
pub fn install_staged(
    state: &Path,
    game: &Game,
    manual_steps: Vec<String>,
    effects: &Effects,
    run: impl FnOnce(&Path, bool) -> io::Result<()>,
) -> Result<InstallResult, journal::InstallError> {
    let begin = journal::InstallError::Begin;
    let root = game.install_dir.canonicalize().map_err(begin)?;
    let exe = resolve_executable(game)
        .ok_or_else(|| begin(io::Error::other("no safe ReShade target")))?;
    let dir = exe.parent().expect("resolved executable has parent");
    let key = format!("steam-{}", game.appid);
    let (verified, id) = journal::install(state, &root, &key, "reshade", None, |writer| {
        if !matches!(game.rendering_api, Some("DirectX 11" | "DirectX 12"))
            || game.bitness != Some(64)
            || !anticheat::detect(game).permits_install()
            || resolve_executable(game).as_ref() != Some(&exe)
        {
            return Err(io::Error::other(
                "ReShade preflight refused the selected game",
            ));
        }
        let destinations: Vec<_> = FILES.iter().map(|name| dir.join(name)).collect();
        let effect_files: Vec<_> = effects
            .files()
            .map(|(path, bytes)| (dir.join(path), bytes))
            .collect();
        writer.preflight_files(
            &[&exe],
            &destinations
                .iter()
                .chain(effect_files.iter().map(|(path, _)| path))
                .map(|p| p.as_path())
                .collect::<Vec<_>>(),
        )?;
        let effect_preimages = effect_files
            .iter()
            .map(|(dest, _)| match dest.symlink_metadata() {
                Ok(meta) if meta.is_file() && meta.len() <= LIMIT => {
                    Ok(format!("sha256:{}", providers::hash_file(dest)?.1))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok("absent".into()),
                Err(e) => Err(e),
                _ => Err(io::Error::other("invalid existing ReShade effect file")),
            })
            .collect::<io::Result<Vec<_>>>()?;
        let stage = tempfile::tempdir()?;
        let target = stage
            .path()
            .join(exe.file_name().expect("resolved file name"));
        // Preserve the real executable for installer PE inspection. Do not
        // hard-link it: a write through the staging path must not reach the game.
        let source = File::open(&exe)?;
        let mut sink = File::options().write(true).create_new(true).open(&target)?;
        let exe_limit = 4 * 1024 * 1024 * 1024;
        if io::copy(&mut source.take(exe_limit + 1), &mut sink)? > exe_limit {
            return Err(io::Error::other("ReShade executable exceeds staging limit"));
        }
        drop(sink);
        let mut before = Vec::new();
        for (name, dest) in FILES.iter().zip(&destinations) {
            let path = stage.path().join(name);
            match dest.symlink_metadata() {
                Ok(_) => {
                    copy_bounded(dest, &path)?;
                    before.push(Some(providers::hash_file(&path)?));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => before.push(None),
                Err(e) => return Err(e),
            }
        }
        let update = before[0].is_some();
        if update && !bridge::has_reshade_proxy(stage.path())? {
            return Err(io::Error::other(
                "refusing to replace an unrelated DXGI proxy",
            ));
        }
        run(&target, update)?;
        let mut outputs = Vec::new();
        for (index, name) in FILES.iter().enumerate() {
            let path = stage.path().join(name);
            match path.symlink_metadata() {
                Ok(meta) if meta.is_file() && meta.len() <= LIMIT => {
                    let mut bytes = Vec::new();
                    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
                    if bytes.len() as u64 > LIMIT {
                        return Err(io::Error::other(format!(
                            "ReShade output exceeds size limit: {name}"
                        )));
                    }
                    if index == 0
                        && (!bytes.windows(7).any(|w| w == b"ReShade")
                            || bytes
                                .windows(b"limited add-on functionality".len())
                                .any(|w| w == b"limited add-on functionality"))
                    {
                        return Err(io::Error::other(
                            "installer did not produce a full add-on ReShade proxy",
                        ));
                    }
                    outputs.push(Some(bytes));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound && index > 1 => outputs.push(None),
                _ => return Err(io::Error::other(format!("invalid ReShade output: {name}"))),
            }
        }
        let mut verified = Vec::new();
        for (((name, dest), previous), output) in
            FILES.iter().zip(&destinations).zip(before).zip(outputs)
        {
            if let Some(bytes) = output {
                let expected =
                    previous.map_or_else(|| "absent".into(), |(_, sha)| format!("sha256:{sha}"));
                writer.replace_if_unchanged(dest, bytes.as_slice(), "ReShade setup", &expected)?;
                verified.push(format!("{name} ({} bytes)", bytes.len()));
            }
        }
        let count = effect_files.len();
        for ((dest, bytes), expected) in effect_files.into_iter().zip(effect_preimages) {
            writer.replace_if_unchanged(&dest, bytes, "ReShade required effects", &expected)?;
        }
        verified.push(format!("{count} required ReShade effect files installed"));
        Ok(verified)
    })?;
    Ok(InstallResult {
        route: "reshade".into(),
        game: game.name.clone(),
        game_dir: dir.into(),
        journal_id: Some(id),
        notes: vec![format!("ReShade {VERSION} installed from staged output")],
        verified,
        manual_steps,
        ..InstallResult::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn validates_staged_outputs_and_rolls_back_live_files() {
        let temp = tempfile::tempdir().unwrap();
        let state = temp.path().join("state");
        let root = temp.path().join("game");
        fs::create_dir(&root).unwrap();
        let exe = root.join("Game.exe");
        fs::write(&exe, b"fixture.exe").unwrap();
        fs::write(root.join("ReShade.ini"), b"old config").unwrap();
        let game = Game {
            appid: "42".into(),
            install_dir: root.clone(),
            launch_exe: Some(exe.clone()),
            bitness: Some(64),
            rendering_api: Some("DirectX 12"),
            ..Game::default()
        };
        let zip = super::super::effects::tests::zip(&["fixture/Shaders/Test.fx"]);
        let effects = super::super::fetch_effects(|url| {
            if url.ends_with(".zip") {
                Ok(io::Cursor::new(zip.clone()))
            } else {
                Err(io::Error::other("fixture manifest unavailable"))
            }
        })
        .unwrap();
        let shader = root.join("reshade-shaders/Shaders/Test.fx");
        let run = |limited| {
            install_staged(&state, &game, vec![], &effects, |staged, update| {
                assert!(!update);
                let dir = staged.parent().unwrap();
                assert_ne!(dir, root);
                assert_eq!(fs::read(staged)?, b"fixture.exe");
                fs::write(staged, b"changed private executable")?;
                let proxy = if limited {
                    "ReShade limited add-on functionality"
                } else {
                    "ReShade fixture"
                };
                fs::write(dir.join(bridge::PROXY), proxy)?;
                fs::write(dir.join("ReShade.ini"), b"new config")
            })
        };
        assert!(run(true).unwrap_err().to_string().contains("full add-on"));
        assert!(!root.join(bridge::PROXY).exists());
        assert_eq!(fs::read(root.join("ReShade.ini")).unwrap(), b"old config");
        let late = install_staged(&state, &game, vec![], &effects, |staged, _| {
            let dir = staged.parent().unwrap();
            fs::write(dir.join(bridge::PROXY), b"ReShade fixture")?;
            fs::write(dir.join("ReShade.ini"), b"installer config")?;
            fs::write(root.join("ReShade.ini"), b"concurrent user edit")
        });
        assert!(late
            .unwrap_err()
            .to_string()
            .contains("changed since preflight"));
        assert!(!root.join(bridge::PROXY).exists());
        assert_eq!(
            fs::read(root.join("ReShade.ini")).unwrap(),
            b"concurrent user edit"
        );
        fs::write(root.join("ReShade.ini"), b"old config").unwrap();
        let late_shader = install_staged(&state, &game, vec![], &effects, |staged, _| {
            let dir = staged.parent().unwrap();
            fs::write(dir.join(bridge::PROXY), b"ReShade fixture")?;
            fs::write(dir.join("ReShade.ini"), b"installer config")?;
            fs::create_dir_all(shader.parent().unwrap())?;
            fs::write(&shader, b"concurrent shader")
        });
        let error = late_shader.unwrap_err().to_string();
        assert!(error.contains("destination already exists"), "{error}");
        assert_eq!(fs::read(&shader).unwrap(), b"concurrent shader");
        assert_eq!(fs::read(root.join("ReShade.ini")).unwrap(), b"old config");
        assert!(!root.join(bridge::PROXY).exists());
        let result = run(false).unwrap();
        assert_eq!(fs::read(&shader).unwrap(), b"fixture");
        assert_eq!(fs::read(&exe).unwrap(), b"fixture.exe");
        assert_eq!(fs::read(root.join("ReShade.ini")).unwrap(), b"new config");
        let id = result.journal_id.unwrap();
        assert!(journal::rollback(&state, &id, None).unwrap().ok);
        assert_eq!(fs::read(&shader).unwrap(), b"concurrent shader");
        assert_eq!(fs::read(root.join("ReShade.ini")).unwrap(), b"old config");
        assert!(!root.join(bridge::PROXY).exists());
    }
}
