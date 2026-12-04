//! User-local desktop registration for a built source checkout.
use crate::package::{desktop_text, icon, invalid, NAME};
use clap::Args;
use std::{
    env, fs,
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Args)]
pub struct Options {
    /// Report whether the entry matches this checkout, without writing.
    #[arg(long, conflicts_with = "uninstall")]
    check: bool,
    /// Remove the checkout's launcher and icons from the user menu.
    #[arg(long)]
    uninstall: bool,
}

fn data_home() -> io::Result<PathBuf> {
    env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".local/share"))
        })
        .ok_or_else(|| invalid("no absolute XDG_DATA_HOME or HOME"))
}

fn safe_parent(root: &Path, relative: &Path, create: bool) -> io::Result<bool> {
    let mut parent = root.to_path_buf();
    for part in relative
        .parent()
        .expect("registered path has a parent")
        .components()
    {
        parent.push(part);
        match fs::symlink_metadata(&parent) {
            Ok(meta) if meta.is_dir() => (),
            Ok(_) => {
                return Err(invalid(format!(
                    "not a plain directory: {}",
                    parent.display()
                )))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound && !create => return Ok(false),
            Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir(&parent)?,
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

fn shell_quote(path: &Path) -> io::Result<String> {
    let path = path
        .to_str()
        .filter(|s| !s.contains(['\n', '\r']))
        .ok_or_else(|| invalid("unsupported checkout path"))?;
    Ok(format!("'{}'", path.replace('\'', "'\\''")))
}

fn entry_exec(path: &Path) -> io::Result<String> {
    let path = path
        .to_str()
        .filter(|s| !s.contains(['\n', '\r']))
        .ok_or_else(|| invalid("unsupported launcher path"))?;
    // Escape both the desktop value and the quoted Exec argument.
    let mut result = String::from("\"");
    for ch in path.chars() {
        match ch {
            '\\' => result.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                result.push_str("\\\\");
                result.push(ch);
            }
            '%' => result.push_str("%%"),
            _ => result.push(ch),
        }
    }
    result.push('"');
    Ok(result)
}

fn publish(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut staging = tempfile::NamedTempFile::new_in(path.parent().expect("parent"))?;
    staging.write_all(bytes)?;
    staging
        .as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    staging.persist(path)?;
    Ok(())
}

pub fn run(checkout: &Path, options: Options) -> io::Result<()> {
    let root = data_home()?;
    let wrapper = PathBuf::from(format!("{NAME}/run.sh"));
    let entry = PathBuf::from(format!("applications/{NAME}.desktop"));
    let image = PathBuf::from(format!("icons/hicolor/256x256/apps/{NAME}.png"));
    if options.uninstall {
        let icons = ["48x48", "128x128", "256x256", "512x512", "scalable"].map(|size| {
            let extension = if size == "scalable" { "svg" } else { "png" };
            PathBuf::from(format!("icons/hicolor/{size}/apps/{NAME}.{extension}"))
        });
        for relative in [wrapper, entry].into_iter().chain(icons) {
            if safe_parent(&root, &relative, false)? {
                let target = root.join(relative);
                match fs::remove_file(&target) {
                    Ok(()) => println!("removed {}", target.display()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
        }
        return Ok(());
    }
    let checkout = checkout.canonicalize()?;
    let launcher = checkout.join("app/build/linux/x64/release/bundle/nvfku_ui");
    for path in [&launcher, &checkout.join("engine-rs/target/release/nvfku")] {
        let meta = fs::metadata(path)?;
        if !meta.is_file() || meta.permissions().mode() & 0o111 == 0 {
            return Err(invalid(format!(
                "build the checkout first: {} is not executable",
                path.display()
            )));
        }
    }
    let script = format!(
        "#!/bin/sh\nexport NVFKU_ENGINE={}\nexec {} \"$@\"\n",
        shell_quote(&checkout)?,
        shell_quote(&launcher)?
    );
    let text = desktop_text(&entry_exec(&root.join(&wrapper))?)
        + "StartupWMClass=com.nvfku.nvfku_ui\nStartupNotify=true\n";
    if options.check {
        for (relative, expected) in [(&wrapper, script.as_bytes()), (&entry, text.as_bytes())] {
            if !safe_parent(&root, relative, false)? || fs::read(root.join(relative))? != expected {
                return Err(invalid(format!(
                    "desktop registration missing or outdated: {}",
                    root.join(relative).display()
                )));
            }
        }
        if !safe_parent(&root, &image, false)?
            || !fs::symlink_metadata(root.join(&image))?.is_file()
        {
            return Err(invalid("desktop icon missing"));
        }
        println!("desktop registration matches {}", checkout.display());
        return Ok(());
    }
    let stage = tempfile::tempdir()?;
    let raster = stage.path().join("icon.png");
    icon(&raster)?;
    fs::create_dir_all(&root)?;
    for relative in [&wrapper, &entry, &image] {
        safe_parent(&root, relative, true)?;
    }
    publish(&root.join(&image), &fs::read(raster)?, 0o644)?;
    publish(&root.join(&wrapper), script.as_bytes(), 0o755)?;
    publish(&root.join(&entry), text.as_bytes(), 0o644)?;
    println!("installed {}", root.join(entry).display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn quotes_checkout_paths_and_rejects_line_breaks() {
        let value = "/tmp/source's $data\\with spaces";
        let quote = shell_quote(Path::new(value)).unwrap();
        let output = Command::new("/bin/sh")
            .args(["-c", &format!("printf '%s' {quote}")])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, value.as_bytes());
        assert_eq!(
            entry_exec(Path::new("/tmp/100%/run me")).unwrap(),
            "\"/tmp/100%%/run me\""
        );
        assert!(shell_quote(Path::new("/tmp/bad\npath")).is_err());
        assert!(entry_exec(Path::new("/tmp/bad\npath")).is_err());
    }

    #[test]
    fn refuses_indirect_registration_directory() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("applications")).unwrap();
        let entry = Path::new("applications/nvfku-swapper.desktop");
        assert!(safe_parent(root.path(), entry, true).is_err());
        assert!(safe_parent(root.path(), entry, false).is_err());
        assert!(fs::read_dir(outside.path()).unwrap().next().is_none());
    }
}
