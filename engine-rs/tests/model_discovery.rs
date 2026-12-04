use nvfku::{model, steam::Game};
use std::fs;

#[test]
fn finds_local_candidates_without_treating_backup_or_wrong_size_as_usable() {
    let root = tempfile::tempdir().unwrap();
    let game_dir = root.path().join("game");
    let backup = game_dir.join("originals").join(model::NAME);
    let exe = game_dir.join("Game.exe");
    let current = game_dir.join(model::NAME);
    let cache = root.path().join("cache");
    let cached = cache.join("weights/v1").join(model::NAME);
    let volume = root.path().join("volume");
    let external = volume.join("DLSS5-Tools/Magpie-v1").join(model::NAME);
    for path in [&backup, &current, &cached, &external] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"not a model").unwrap();
    }
    let game = Game {
        install_dir: game_dir,
        launch_exe: Some(exe),
        nvngx_dlssnr: vec![backup, current.clone()],
        detection_complete: Some(true),
        ..Game::default()
    };
    let candidates = model::discover(&cache, &game, [volume]).unwrap();
    assert_eq!(candidates.len(), 3);
    assert_eq!(candidates[0].path, current);
    assert!(candidates[0].inside_game);
    assert!(candidates.iter().any(|c| c.path == cached));
    assert!(candidates.iter().any(|c| c.path == external));
    assert!(candidates
        .iter()
        .all(|c| c.verdict == model::Verdict::UnknownSize && c.sha256.is_none()));
    assert!(model::best(&candidates).is_none());
}

#[test]
fn incomplete_game_inventory_does_not_assert_absence() {
    let root = tempfile::tempdir().unwrap();
    let mut game = Game {
        install_dir: root.path().into(),
        detection_complete: Some(false),
        detection_warnings: vec!["fixture budget exceeded".into()],
        ..Game::default()
    };
    let error = model::discover(root.path(), &game, []).unwrap_err();
    assert!(error
        .to_string()
        .contains("absence is not established: fixture budget exceeded"));
    game.detection_complete = Some(true);
    assert!(model::discover(root.path(), &game, []).unwrap().is_empty());
}
