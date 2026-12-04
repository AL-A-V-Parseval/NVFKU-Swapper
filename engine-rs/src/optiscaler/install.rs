//! Apply an A2 installation from an integrity-checked component archive.
use super::{choose_payload, render_ini, seed_ini, select_proxy};
use crate::{anticheat, archive, journal, model, profile, providers::hash_file, steam::Game};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize)]
pub struct InstallResult {
    pub route: &'static str,
    pub game: String,
    pub game_dir: PathBuf,
    pub journal_id: String,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
    pub verified: Vec<String>,
    pub manual_steps: Vec<String>,
    pub launch_options: String,
}

fn preflight(game: &Game) -> io::Result<()> {
    if game.bitness != Some(64)
        || !matches!(game.rendering_api, Some("DirectX 11" | "DirectX 12"))
        || game.native_dlss.is_empty()
    {
        return Err(io::Error::other(
            "A2 requires a 64-bit DirectX 11/12 game with native DLSS",
        ));
    }
    let evidence = anticheat::detect(game);
    if !evidence.permits_install() {
        return Err(io::Error::other(if evidence.products.is_empty() {
            "anti-cheat inspection incomplete".into()
        } else {
            format!("anti-cheat detected: {}", evidence.products.join(", "))
        }));
    }
    Ok(())
}

/// The caller resolves the component and verifies cache integrity before passing
/// the archive. This function never accesses the network or edits Steam VDF.
pub fn install_local(
    state: &Path,
    game: &Game,
    archive_path: &Path,
    version: &str,
    candidates: &[model::Candidate],
    scale: Option<i64>,
    mut progress: impl FnMut(&str),
) -> Result<InstallResult, journal::InstallError> {
    install_with_model_size(
        state,
        game,
        archive_path,
        version,
        candidates,
        scale,
        &mut progress,
        model::TESTED_SIZE,
    )
}

#[allow(clippy::too_many_arguments)] // Private seam for real writes with small fixture models.
fn install_with_model_size(
    state: &Path,
    game: &Game,
    archive_path: &Path,
    version: &str,
    candidates: &[model::Candidate],
    scale: Option<i64>,
    progress: &mut impl FnMut(&str),
    expected_size: u64,
) -> Result<InstallResult, journal::InstallError> {
    let begin = journal::InstallError::Begin;
    preflight(game).map_err(begin)?;
    let model = model::best(candidates)
        .ok_or_else(|| begin(io::Error::other("no usable nvngx_dlssnr.dll found")))?;
    let digest = model
        .sha256
        .as_deref()
        .ok_or_else(|| begin(io::Error::other("model has no verified fingerprint")))?;
    let model_file = crate::model::verified_copy(model, digest, expected_size).map_err(begin)?;
    let key = format!("steam-{}", game.appid);
    let root = game.install_dir.canonicalize().map_err(begin)?;
    let launch = game
        .launch_exe
        .as_ref()
        .ok_or_else(|| begin(io::Error::other("game executable was not identified")))?;
    let relative = launch
        .strip_prefix(&game.install_dir)
        .map_err(|_| begin(io::Error::other("executable outside game root")))?;
    if relative
        .components()
        .any(|part| !matches!(part, std::path::Component::Normal(_)))
        || relative.as_os_str().is_empty()
    {
        return Err(begin(io::Error::other("invalid executable path")));
    }
    let launch = root.join(relative);
    let dir = launch.parent().expect("scoped executable");
    let staged = archive::extract_7z(archive_path).map_err(begin)?;
    let ((profile_path, proxy, verdict), journal_id) =
        journal::install(state, &root, &key, "a2", None, |writer| {
            writer.preflight_files(&[&launch], &[&launch])?;
            preflight(game)?;
            let mut settings = profile::read(state, &key, "a2")?;
            let scale = scale
                .or_else(|| settings.get("working_scale").and_then(Value::as_i64))
                .unwrap_or(100);
            let old = settings.get("proxy_name").and_then(Value::as_str);
            let marker = settings.get("installed_proxy_name").and_then(Value::as_str);
            let (proxy, reuse) = select_proxy(dir, old, marker)?;
            let target = dir.join(proxy);
            let source = choose_payload(&staged.files, proxy)
                .ok_or_else(|| io::Error::other("OptiScaler archive contains no DLL"))?;
            let model_target = dir.join(model::NAME);
            let ini = dir.join("OptiScaler.ini");
            writer.preflight_files(&[source], &[&target, &model_target, &ini])?;
            let (existing, ini_before) = match ini.symlink_metadata() {
                Ok(meta) if meta.is_file() => {
                    let bytes = read_ini_bytes(&ini)?;
                    use sha2::{Digest, Sha256};
                    let before = format!("sha256:{:x}", Sha256::digest(&bytes));
                    (Some(String::from_utf8_lossy(&bytes).into_owned()), before)
                }
                Ok(_) => return Err(io::Error::other("OptiScaler.ini is not a regular file")),
                Err(err) if err.kind() == io::ErrorKind::NotFound => (
                    seed_ini(&staged.files)
                        .map(read_ini_bytes)
                        .transpose()?
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()),
                    "absent".into(),
                ),
                Err(err) => return Err(err),
            };
            let ini_text = render_ini(existing.as_deref(), scale)?;
            let payload_digest = hash_file(source)?.1;
            let proxy_before = if reuse {
                let (_, current) = hash_file(&target)?;
                if settings
                    .get("proxy_sha256")
                    .and_then(Value::as_str)
                    .is_some_and(|expected| expected != current)
                {
                    return Err(io::Error::other(
                        "existing OptiScaler proxy changed since installation",
                    ));
                }
                Some(format!("sha256:{current}"))
            } else {
                None
            };
            progress(&format!("  [1/3] proxy DLL -> {proxy}"));
            let source_label = format!("OptiScaler {version}");
            if let Some(before) = proxy_before {
                writer.replace_if_unchanged(
                    &target,
                    File::open(source)?,
                    &source_label,
                    &before,
                )?;
            } else {
                writer.create_file(&target, File::open(source)?, &source_label)?;
            }
            progress("  [2/3] model");
            let same_model = model.path.canonicalize()? == model_target
                && model_target.symlink_metadata()?.is_file();
            if same_model && hash_file(&model_target)? != (model.size, digest.to_owned()) {
                return Err(io::Error::other(
                    "model beside executable changed since discovery",
                ));
            }
            if !same_model {
                writer.replace(&model_target, model_file.reopen()?, "NVIDIA model", false)?;
            }
            progress(&format!(
                "  [3/3] OptiScaler.ini ([DlssNr] WorkingScale={scale})"
            ));
            writer.replace_if_unchanged(
                &ini,
                ini_text.as_bytes(),
                "nvfku generated [DlssNr] section",
                &ini_before,
            )?;
            let verdict = if model.verdict == model::Verdict::Tested {
                "tested"
            } else {
                "untested"
            };
            let fields = json!({
                "installed_at": writer.created_at(), "journal_id": writer.id(), "exe_dir": dir,
                "proxy_name": proxy, "installed_proxy_name": proxy, "proxy_sha256": payload_digest,
                "working_scale": scale, "optiscaler_version": version, "model_source": model.path,
                "model_verdict": verdict,
            });
            if let Value::Object(fields) = fields {
                settings.extend(fields);
            }
            Ok((writer.write_profile(settings)?, proxy, verdict))
        })?;
    Ok(InstallResult {
        route: "a2",
        game: game.name.clone(),
        game_dir: game.install_dir.clone(),
        journal_id,
        notes: vec![format!("state written to {}", profile_path.display())],
        verified: if verdict == "tested" {
            vec![format!("{} is the measured-stable build", model::NAME)]
        } else {
            vec![]
        },
        warnings: if verdict == "untested" {
            vec![format!(
                "{} is not the measured-stable build (sha256 {}...)",
                model::NAME,
                &digest[..16]
            )]
        } else {
            vec![]
        },
        manual_steps: vec![
            "Launch with the launch options above and enable DLSS in the game.".into(),
            "Open the OptiScaler overlay (Insert by default) to check DLSS-NR.".into(),
        ],
        launch_options: super::launch_options(proxy),
    })
}

fn read_ini_bytes(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::other("OptiScaler.ini exceeds size limit"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    use std::fs;

    #[test]
    fn installs_and_undoes_a2_without_overwriting_existing_proxy() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let root = tmp.path().join("game");
        fs::create_dir(&root).unwrap();
        let game = Game {
            appid: "42".into(),
            name: "Fixture".into(),
            install_dir: root.clone(),
            launch_exe: Some(root.join("Game.exe")),
            bitness: Some(64),
            rendering_api: Some("DirectX 12"),
            native_dlss: vec![root.join("nvngx_dlss.dll")],
            ..Game::default()
        };
        fs::write(root.join("Game.exe"), b"fixture exe").unwrap();
        fs::write(root.join("nvngx_dlss.dll"), b"fixture dlss").unwrap();
        fs::write(root.join("dxgi.dll"), b"existing proxy").unwrap();
        let ini = root.join("OptiScaler.ini");
        let original_ini = b"[General]\nKeep=true\n";
        fs::write(&ini, original_ini).unwrap();
        let model_path = tmp.path().join("model");
        fs::write(&model_path, b"fixture model").unwrap();
        let (size, digest) = hash_file(&model_path).unwrap();
        let candidates = [model::Candidate {
            path: model_path,
            size,
            sha256: Some(digest),
            verdict: model::Verdict::Untested,
            inside_game: false,
        }];
        let archive = tmp.path().join("fixture.7z");
        let mut writer = ArchiveWriter::new(File::create(&archive).unwrap()).unwrap();
        writer
            .push_archive_entry(
                ArchiveEntry::new_file("DX12/OptiScaler.dll"),
                Some(&b"fixture OptiScaler"[..]),
            )
            .unwrap();
        writer.finish().unwrap();
        let preview = super::super::plan(
            &game,
            Err("offline fixture"),
            Ok(&candidates),
            None,
            None,
            true,
        );
        assert!(preview.viable());
        assert!(preview.checks.iter().any(|check| check.name == "渲染 API"));
        assert!(!root.join("winmm.dll").exists());
        let mut events = Vec::new();
        let result = install_with_model_size(
            &state,
            &game,
            &archive,
            "v1",
            &candidates,
            Some(77),
            &mut |msg| events.push(msg.to_owned()),
            size,
        )
        .unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(
            preview.launch_options.as_deref(),
            Some(result.launch_options.as_str())
        );
        assert_eq!(
            result.launch_options,
            r#"WINEDLLOVERRIDES="winmm=n,b" %command%"#
        );
        assert_eq!(fs::read(root.join("dxgi.dll")).unwrap(), b"existing proxy");
        assert_eq!(
            fs::read(root.join("winmm.dll")).unwrap(),
            b"fixture OptiScaler"
        );
        assert_eq!(fs::read(root.join(model::NAME)).unwrap(), b"fixture model");
        assert!(fs::read_to_string(&ini)
            .unwrap()
            .contains("WorkingScale=77"));
        assert_eq!(
            profile::read(&state, "steam-42", "a2").unwrap()["journal_id"],
            result.journal_id
        );
        assert!(
            journal::rollback(&state, &result.journal_id, None)
                .unwrap()
                .ok
        );
        assert_eq!(fs::read(&ini).unwrap(), original_ini);
        assert!(!root.join("winmm.dll").exists());
        assert!(!root.join(model::NAME).exists());
        assert!(!state.join("profiles/steam-42/a2.json").exists());
        assert_eq!(fs::read(root.join("dxgi.dll")).unwrap(), b"existing proxy");

        // Simulate a destination appearing after proxy selection, before the write.
        let refused = install_with_model_size(
            &state,
            &game,
            &archive,
            "v1",
            &candidates,
            None,
            &mut |msg| {
                if msg.contains("[1/3]") {
                    fs::write(root.join("winmm.dll"), b"late arrival").unwrap();
                }
            },
            size,
        )
        .unwrap_err();
        assert!(refused.to_string().contains("destination already exists"));
        assert_eq!(fs::read(root.join("winmm.dll")).unwrap(), b"late arrival");
        assert_eq!(fs::read(&ini).unwrap(), original_ini);

        let refused = install_with_model_size(
            &state,
            &game,
            &archive,
            "v1",
            &candidates,
            None,
            &mut |msg| {
                if msg.contains("[3/3]") {
                    fs::write(&ini, b"user changed INI").unwrap();
                }
            },
            size,
        )
        .unwrap_err();
        assert!(refused
            .to_string()
            .contains("destination changed since preflight"));
        assert!(!root.join("d3d11.dll").exists());
        assert!(!root.join(model::NAME).exists());
        assert_eq!(fs::read(ini).unwrap(), b"user changed INI");
    }
}
