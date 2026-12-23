use std::{env, fs, io, path::Path, process::Command, sync::Mutex};

// First tool is the package's availability probe.
const PACKAGES: &[(&str, &[&str])] = &[
    ("ffmpeg", &["ffmpeg", "ffprobe"]),
    (
        "imagemagick",
        &[
            "convert",
            "identify",
            "magick",
            "mogrify",
            "montage",
            "composite",
            "compare",
        ],
    ),
    ("tesseract-ocr", &["tesseract"]),
    ("mediainfo", &["mediainfo"]),
    ("sox", &["sox", "soxi"]),
    ("graphicsmagick", &["gm"]),
    (
        "poppler-utils",
        &[
            "pdftotext",
            "pdfinfo",
            "pdftoppm",
            "pdftocairo",
            "pdfimages",
            "pdffonts",
            "pdfseparate",
            "pdfunite",
            "pdfattach",
            "pdfdetach",
            "pdfsig",
            "pdftohtml",
        ],
    ),
];

fn resolve(name: &str) -> Option<(&'static str, &'static str)> {
    for &(package, tools) in PACKAGES {
        if name == package {
            return Some((package, tools[0]));
        }
        if let Some(&tool) = tools.iter().find(|&&t| t == name) {
            return Some((package, tool));
        }
    }
    None
}

fn executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    meta.is_file()
}

pub fn command(tool: &str) -> Option<Command> {
    let (package, tool) = resolve(tool)?;
    let root = env::current_dir()
        .ok()?
        .join(".ratko")
        .join(package)
        .join("usr");
    for usr in [&*root, Path::new("/usr")] {
        let bin = usr.join("bin");
        let mut exe = bin.join(tool);
        let mut subcommand = false;
        if package == "imagemagick" && !executable(&exe) {
            // dpkg-deb does not run update-alternatives.
            exe = bin.join(format!("{tool}-im6.q16"));
            if !executable(&exe) && tool != "magick" {
                exe = bin.join("magick");
                subcommand = tool != "convert";
            }
        }
        if !executable(&exe) {
            continue;
        }
        let mut cmd = Command::new(exe);
        if subcommand {
            cmd.arg(tool);
        }
        if usr == root {
            let lib = usr.join(format!("lib/{}-linux-gnu", env::consts::ARCH));
            cmd.env(
                "LD_LIBRARY_PATH",
                env::join_paths([lib.clone(), lib.join("pulseaudio"), usr.join("lib")]).ok()?,
            );
            let tess = usr.join("share/tesseract-ocr/5/tessdata");
            if package == "tesseract-ocr" && tess.is_dir() {
                cmd.env("TESSDATA_PREFIX", tess);
            }
        }
        return Some(cmd);
    }
    None
}

fn run(cmd: &mut Command) -> io::Result<()> {
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "{:?}: {}: {}",
            cmd.get_program(),
            out.status,
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

fn download(package: &'static str) -> io::Result<()> {
    if !cfg!(target_os = "linux") || !Path::new("/etc/debian_version").is_file() {
        return Err(io::Error::other("Автозагрузка требует Debian и apt-get"));
    }
    let root = env::current_dir()?.join(".ratko").join(package);
    let mut dirs = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dirs.mode(0o700);
    }
    dirs.recursive(true).create(&root)?;
    let cache = tempfile::tempdir_in(&root)?;
    // Use the host's signed APT indexes and dpkg status for dependency resolution.
    // Only the private archive cache is unpacked; never invoke dpkg --install.
    run(Command::new("/usr/bin/apt-get")
        .env_remove("APT_CONFIG")
        .args([
            "-o",
            "Debug::NoLocking=true",
            "-o",
            "Dir::Cache::pkgcache=",
            "-o",
            "Dir::Cache::srcpkgcache=",
            "-o",
            "APT::Get::AllowUnauthenticated=false",
            "-o",
            "Acquire::AllowInsecureRepositories=false",
            "-o",
        ])
        .arg(format!("Dir::Cache::archives={}", cache.path().display()))
        .args([
            "--download-only",
            "--no-install-recommends",
            "--reinstall",
            "--no-remove",
            "-y",
            "install",
            package,
        ]))?;
    for entry in fs::read_dir(cache.path())? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file() && path.extension().is_some_and(|s| s == "deb") {
            run(Command::new("/usr/bin/dpkg-deb")
                .arg("-x")
                .arg(path)
                .arg(&root))?;
        }
    }
    Ok(())
}

pub async fn ensure(packages: &[String]) -> Result<(), String> {
    let requested = packages
        .iter()
        .map(|name| {
            resolve(name).ok_or_else(|| format!("Неизвестная нативная зависимость: {name}"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    tokio::task::spawn_blocking(move || {
        static LOCK: Mutex<()> = Mutex::new(());
        let _guard = LOCK.lock().map_err(|e| e.to_string())?;
        for (package, tool) in requested {
            if command(tool).is_none() {
                download(package).map_err(|e| format!("{package}: {e}"))?;
                command(tool).ok_or_else(|| format!("{package}: не найден {tool}"))?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn closed_table() {
        assert_eq!(resolve("ffprobe"), Some(("ffmpeg", "ffprobe")));
        assert_eq!(resolve("tesseract"), resolve("tesseract-ocr"));
        assert_eq!(resolve("pdfinfo"), Some(("poppler-utils", "pdfinfo")));
        for invalid in [
            "",
            "curl",
            "../ffmpeg",
            "--allow-unauthenticated",
            "sox=1",
            "ffmpeg;id",
        ] {
            assert!(command(invalid).is_none());
            assert!(ensure(&[invalid.into()]).await.is_err());
        }
    }

    #[test]
    #[ignore = "Requires local FFmpeg"]
    fn local_version() {
        let mut cmd = command("ffmpeg").unwrap();
        assert!(Path::new(cmd.get_program()).ends_with(".ratko/ffmpeg/usr/bin/ffmpeg"));
        let out = cmd.arg("-version").output().unwrap();
        assert!(out.status.success());
        assert!(out.stdout.starts_with(b"ffmpeg version"));
    }
}
