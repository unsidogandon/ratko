use super::{HostState, MAX_MEDIA_BYTES};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

// No playlists, image sequences, devices, or demuxers that resolve external media.
const FORMATS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,flv,mpeg,mpegts,ogg,mp3,wav,flac,aac,ac3,aiff,amr,gif,png_pipe,jpeg_pipe,webp_pipe";
const LIMIT: u64 = MAX_MEDIA_BYTES as u64;

fn integer(s: &str, max: u32) -> bool {
    s.parse::<u32>().is_ok_and(|n| n > 0 && n <= max) && s.bytes().all(|b| b.is_ascii_digit())
}

fn decimal(s: &str, max: f64) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && s.parse::<f64>().is_ok_and(|n| n > 0.0 && n <= max)
}

fn dimensions(s: &str, sep: char) -> bool {
    let Some((w, h)) = s.split_once(sep) else {
        return false;
    };
    let auto = |v: &str| sep == ':' && matches!(v, "-1" | "-2");
    (integer(w, 4096) && (integer(h, 4096) || auto(h))) || (auto(w) && integer(h, 4096))
}

fn filters(s: &str) -> bool {
    let (mut scale, mut fps) = (false, false);
    for part in s.split(',') {
        match part.split_once('=') {
            Some(("scale", v))
                if !scale && dimensions(v.strip_suffix(":flags=lanczos").unwrap_or(v), ':') =>
            {
                scale = true
            }
            Some(("fps", v)) if !fps && decimal(v, 60.) => fps = true,
            _ => return false,
        }
    }
    true
}

fn allowed(key: &str, v: &str, probe: bool) -> bool {
    if probe {
        return match key {
            "-of" | "-print_format" => matches!(
                v,
                "json" | "default" | "csv" | "csv=p=0" | "default=noprint_wrappers=1:nokey=1"
            ),
            "-select_streams" => matches!(v, "a" | "v" | "a:0" | "v:0"),
            "-show_entries" => v
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_=:,".contains(&b)),
            _ => false,
        };
    }
    match key {
        "-c:a" | "-acodec" => matches!(
            v,
            "copy"
                | "aac"
                | "libmp3lame"
                | "libopus"
                | "libvorbis"
                | "pcm_s16le"
                | "pcm_s24le"
                | "flac"
                | "alac"
        ),
        "-c:v" | "-vcodec" => matches!(
            v,
            "copy"
                | "libx264"
                | "libvpx-vp9"
                | "libvpx"
                | "mpeg4"
                | "mjpeg"
                | "png"
                | "libwebp"
                | "gif"
        ),
        "-c" | "-codec" => v == "copy",
        "-b:a" | "-ab" | "-b:v" => v
            .strip_suffix('k')
            .is_some_and(|n| integer(n, if key == "-b:v" { 20000 } else { 512 })),
        "-ar" => matches!(
            v,
            "8000" | "12000" | "16000" | "22050" | "24000" | "32000" | "44100" | "48000" | "96000"
        ),
        "-ac" => matches!(v, "1" | "2"),
        "-crf" | "-q:v" | "-q:a" => v == "0" || integer(v, 51),
        "-preset" => matches!(
            v,
            "ultrafast" | "superfast" | "veryfast" | "faster" | "fast" | "medium"
        ),
        "-pix_fmt" => matches!(v, "yuv420p" | "yuva420p" | "rgb24" | "rgba" | "gray"),
        "-movflags" => matches!(v, "faststart" | "+faststart"),
        "-vf" | "-filter:v" => filters(v),
        "-s" | "-s:v" => dimensions(v, 'x'),
        "-r" | "-r:v" => decimal(v, 60.),
        "-frames:v" | "-vframes" => integer(v, 36000),
        "-t" => decimal(v, 3600.),
        "-ss" => v == "0" || decimal(v, 86400.),
        "-map" => matches!(v, "0:a:0" | "0:v:0" | "0:a:0?" | "0:v:0?"),
        "-map_metadata" => v == "-1",
        "-f" => matches!(
            v,
            "ogg"
                | "opus"
                | "mp3"
                | "wav"
                | "flac"
                | "adts"
                | "mp4"
                | "ipod"
                | "webm"
                | "matroska"
                | "gif"
        ),
        _ => false,
    }
}

struct Request<'a> {
    input: &'a str,
    output: Option<&'a str>,
    options: Vec<&'a str>,
}

fn parse(args: &[String], probe: bool) -> Result<Request<'_>, String> {
    if args.len() > 64 || args.iter().any(|s| s.is_empty() || s.len() > 256) {
        return Err("Invalid media arguments".into());
    }
    let mut it = args.iter().map(String::as_str);
    let mut input = None;
    let mut output = None;
    let mut options = Vec::new();
    while let Some(k) = it.next() {
        match k {
            "-hide_banner" | "-nostdin" | "-y" | "-nostats" => (),
            "-v" | "-loglevel"
                if matches!(
                    it.next(),
                    Some("quiet" | "panic" | "fatal" | "error" | "warning")
                ) =>
            {
                ()
            }
            "-i" if input.is_none() => input = Some(it.next().ok_or("Missing input")?),
            "-show_format" | "-show_streams" if probe => options.push(k),
            "-vn" | "-an" | "-sn" | "-dn" | "-shortest" if !probe => options.push(k),
            _ if k.starts_with('-') => {
                let v = it.next().ok_or("Missing option value")?;
                if !allowed(k, v, probe) {
                    return Err("Unsupported media option".into());
                }
                options.extend([k, v]);
            }
            _ if it.len() == 0 && probe && input.is_none() => input = Some(k),
            _ if it.len() == 0 && !probe => output = Some(k),
            _ => return Err("Unexpected media argument".into()),
        }
    }
    if !probe && output.is_none() {
        return Err("Missing output".into());
    }
    Ok(Request {
        input: input.ok_or("Missing input")?,
        output,
        options,
    })
}

fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    let stem = stem.strip_prefix('@').unwrap_or(stem);
    if stem.is_empty()
        || stem.starts_with(['.', '-'])
        || stem.contains("..")
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
    {
        return None;
    }
    let ext = ext.to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "mp3"
            | "m4a"
            | "aac"
            | "ogg"
            | "oga"
            | "opus"
            | "wav"
            | "flac"
            | "mp4"
            | "mov"
            | "webm"
            | "mkv"
            | "avi"
            | "gif"
            | "jpg"
            | "jpeg"
            | "png"
            | "webp"
    )
    .then_some(ext)
}

fn io_error(e: std::io::Error) -> String {
    e.to_string()
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn limits(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    #[repr(C)]
    struct Limit {
        soft: u64,
        hard: u64,
    }
    unsafe extern "C" {
        fn setrlimit(resource: i32, limit: *const Limit) -> i32;
    }
    // Linux RLIMIT_CPU, RLIMIT_FSIZE and RLIMIT_AS. Only async-signal-safe
    // calls are permitted between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            for (resource, n) in [(0, 30), (1, LIMIT + 1), (9, 1536 << 20)] {
                if setrlimit(resource, &Limit { soft: n, hard: n }) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

fn capture(mut pipe: impl Read) -> std::io::Result<String> {
    let mut buf = Vec::new();
    pipe.by_ref().take(256 * 1024).read_to_end(&mut buf)?;
    std::io::copy(&mut pipe, &mut std::io::sink())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn execute(cmd: &mut Command) -> Result<(i32, String, String), String> {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    limits(cmd);
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(io_error)?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let out = thread::spawn(move || capture(stdout));
    let err = thread::spawn(move || capture(stderr));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if start.elapsed() < Duration::from_secs(30) => {
                thread::sleep(Duration::from_millis(25))
            }
            result => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(result
                    .err()
                    .map(io_error)
                    .unwrap_or_else(|| "Media timeout".into()));
            }
        }
    };
    let stdout = out
        .join()
        .map_err(|_| "Media reader failed")?
        .map_err(io_error)?;
    let stderr = err
        .join()
        .map_err(|_| "Media reader failed")?
        .map_err(io_error)?;
    Ok((status?.code().unwrap_or(-1), stdout, stderr))
}

pub(super) fn run(host: &mut HostState, args: &[String]) -> Result<Value, String> {
    let tool = match args.first().map(String::as_str) {
        Some("ffmpeg") => "ffmpeg",
        Some("ffprobe") => "ffprobe",
        _ => return Err("Unsupported media tool".into()),
    };
    let probe = tool == "ffprobe";
    let req = parse(&args[1..], probe)?;
    let (source, _) = host
        .files
        .get(req.input)
        .ok_or("Unknown input token")?
        .clone();
    let meta = source.symlink_metadata().map_err(io_error)?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err("Invalid media input".into());
    }
    let target = if let Some(key) = req.output {
        if key == req.input {
            return Err("Cannot overwrite input".into());
        }
        let name = host.files.get(key).map(|(_, n)| n.as_str()).unwrap_or(key);
        let ext = match extension(name) {
            Some(ext) => ext,
            // mktemp may have no suffix. In this case require a validated muxer.
            None if host.files.contains_key(key) && req.options.contains(&"-f") => "bin".into(),
            None => return Err("Unsupported output name".into()),
        };
        Some((key, name.to_owned(), ext))
    } else {
        None
    };
    let mut cmd = crate::native_deps::command(tool).ok_or("Media tool unavailable")?;
    let dir = host.ensure_temp_dir()?.to_owned();
    let work = tempfile::tempdir_in(&dir).map_err(io_error)?;
    // Fixed local names keep token strings and host paths out of FFmpeg's URL parser.
    fs::copy(source, work.path().join("input")).map_err(io_error)?;
    cmd.current_dir(work.path())
        .env_remove("FFREPORT")
        .env("OPENBLAS_NUM_THREADS", "1")
        .args([
            "-hide_banner",
            "-v",
            "error",
            "-max_alloc",
            "134217728",
            "-threads",
            "2",
            "-max_pixels",
            "16777216",
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            FORMATS,
        ]);
    let mut output = None;
    if let Some((_, _, ext)) = &target {
        let file = tempfile::Builder::new()
            .suffix(&format!(".{ext}"))
            .tempfile_in(work.path())
            .map_err(io_error)?;
        cmd.args([
            "-nostdin",
            "-y",
            "-filter_threads",
            "2",
            "-i",
            "input",
            "-sn",
            "-dn",
        ])
        .args(req.options)
        .args(["-threads", "2", "-fs"])
        .arg((LIMIT + 1).to_string())
        .arg(file.path().file_name().unwrap());
        output = Some(file);
    } else {
        cmd.args(req.options).args(["-i", "input"]);
    }
    let (code, stdout, stderr) = execute(&mut cmd)?;
    if let (0, Some((key, name, _)), Some(file)) = (code, target, output) {
        let size = file.as_file().metadata().map_err(io_error)?.len();
        if size == 0 || size > LIMIT {
            return Err("Invalid media output size".into());
        }
        let dest = dir.join(file.path().file_name().unwrap());
        file.persist_noclobber(&dest)
            .map_err(|e| io_error(e.error))?;
        if let Some((old, _)) = host.files.insert(key.into(), (dest, name)) {
            if old.parent() == Some(dir.as_path()) && !host.files.values().any(|(p, _)| p == &old) {
                let _ = fs::remove_file(old);
            }
        }
    }
    Ok(json!({"returncode":code,"stdout":stdout,"stderr":stderr}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> HostState {
        let mut host = HostState::empty(wasmi::StoreLimitsBuilder::new().build());
        let path = host.ensure_temp_dir().unwrap().join("sample");
        image::RgbImage::new(32, 24)
            .save_with_format(&path, image::ImageFormat::Png)
            .unwrap();
        host.files
            .insert("@tmp_0".into(), (path, "sample.png".into()));
        host
    }

    fn args(line: &str) -> Vec<String> {
        line.split_ascii_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn rejects_unsafe_grammar() {
        for line in [
            "-i x -vf movie=/etc/passwd out.mp4",
            "-i x -vf scale=32:32,subtitles=secret out.mp4",
            "-i x -vf fps=30;null out.mp4",
            "-i x -vf scale=100000:2 out.mp4",
            "-i x -filter_complex null out.mp4",
            "-i x -protocol_whitelist http out.mp4",
            "-i x -f hls out.mp4",
            "-i x -i y out.mp4",
            "-i x -report out.mp4",
            "-i x -c:v libx264;id out.mp4",
        ] {
            assert!(parse(&args(line), false).is_err(), "{line}");
        }
        assert!(parse(&args("-of json -show_entries format=duration x"), true).is_ok());
        assert!(parse(&args("-show_data -i x"), true).is_err());
        for name in [
            "../x.mp4",
            "/tmp/x.mp4",
            "a\\x.mp4",
            "file:x.mp4",
            "http://a.mp4",
            "%d.png",
            "x.m3u8",
            "x;id.mp4",
            "-x.wav",
        ] {
            assert!(extension(name).is_none(), "{name}");
        }
    }

    #[test]
    fn requires_tokens_and_distinct_output() {
        let mut host = fixture();
        for line in [
            "sh -c id",
            "ffprobe /etc/passwd",
            "ffmpeg -i https://example.org out.mp4",
            "ffmpeg -i @tmp_0 @tmp_0",
            "ffmpeg -i @tmp_0 ../out.png",
        ] {
            assert!(run(&mut host, &args(line)).is_err(), "{line}");
        }
        assert_eq!(host.files.len(), 1);
    }

    #[test]
    fn converts_and_probes_local_image() {
        if crate::native_deps::command("ffmpeg").is_none() {
            return;
        }
        let mut host = fixture();
        let result = run(
            &mut host,
            &args("ffmpeg -y -i @tmp_0 -vf scale=16:12,fps=25 -frames:v 1 @small.png"),
        )
        .unwrap();
        assert_eq!(result["returncode"], 0, "{result}");
        let path = &host.files["@small.png"].0;
        assert!(path.starts_with(host.temp_dir.as_ref().unwrap().path()));
        assert_eq!(image::image_dimensions(path).unwrap(), (16, 12));
        if crate::native_deps::command("ffprobe").is_some() {
            let result = run(
                &mut host,
                &args("ffprobe -v error -of json -show_entries stream=width,height @small.png"),
            )
            .unwrap();
            assert_eq!(result["returncode"], 0, "{result}");
            let data: Value = serde_json::from_str(result["stdout"].as_str().unwrap()).unwrap();
            assert_eq!(data["streams"][0]["width"], 16);
        }
    }
}
