use super::*;
use grammers_client::{media::Media, message::InputMessage, tl};
use image::{ImageFormat, codecs::jpeg::JpegEncoder, imageops::FilterType};
use std::{io::Cursor, path::Path, sync::LazyLock, time::Duration};
use tokio::sync::Semaphore;

const MAX: usize = 100 * 1024 * 1024;
static SEMAPHORE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(2));

enum Kind {
    Photo,
    Video,
    StaticSticker {
        alt: String,
    },
    VideoSticker {
        alt: String,
        resolution: Option<(i32, i32)>,
        duration: f64,
    },
}

fn scaled(level: u8, first: u32, last: u32) -> u32 {
    (first as f64 - (level - 1) as f64 * (first - last) as f64 / 49.).round() as u32
}

fn scaled_dimensions(w: u32, h: u32, level: u8, max_side: Option<u32>) -> (u32, u32) {
    let scale = 1. - f64::from(level - 1) * 0.92 / 49.;
    let mut nw = ((w as f64 * scale).round() as u32).max(16);
    let mut nh = ((h as f64 * scale).round() as u32).max(16);
    if let Some(limit) = max_side {
        let longest = nw.max(nh);
        if longest > limit {
            let ratio = limit as f64 / longest as f64;
            nw = ((nw as f64 * ratio).round() as u32).max(16);
            nh = ((nh as f64 * ratio).round() as u32).max(16);
        }
    }
    (nw, nh)
}

fn fit_even(w: u32, h: u32, max_dim: u32) -> (i32, i32) {
    let (w, h) = (w.max(2), h.max(2));
    let longest = w.max(h);
    let (nw, nh) = if longest > max_dim {
        let ratio = max_dim as f64 / longest as f64;
        (
            (w as f64 * ratio).round() as u32,
            (h as f64 * ratio).round() as u32,
        )
    } else {
        (w, h)
    };
    (((nw & !1).max(2)) as i32, ((nh & !1).max(2)) as i32)
}

fn compress(data: &[u8], level: u8, webp: bool) -> image::ImageResult<Vec<u8>> {
    let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(128 * 1024 * 1024);
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    reader.limits(limits);
    let photo = reader.decode()?;
    let (width, height) =
        scaled_dimensions(photo.width(), photo.height(), level, webp.then_some(512));
    let resized = photo.resize_exact(width, height, FilterType::Lanczos3);
    let mut bytes = Vec::new();
    if webp {
        resized.write_to(&mut Cursor::new(&mut bytes), ImageFormat::WebP)?;
    } else {
        JpegEncoder::new_with_quality(&mut bytes, scaled(level, 70, 2) as u8)
            .encode_image(&resized.to_rgb8())?;
    }
    Ok(bytes)
}
fn ffmpeg() -> std::io::Result<tokio::process::Command> {
    crate::native_deps::command("ffmpeg")
        .map(Into::into)
        .ok_or_else(|| std::io::Error::other("FFmpeg не найден"))
}
async fn webp_ffmpeg(
    input: &Path,
    output: &Path,
    width: u32,
    height: u32,
    level: u8,
) -> std::io::Result<()> {
    let quality = scaled(level, 75, 1);
    let mut cmd = ffmpeg()?;
    cmd.kill_on_drop(true)
        .args([
            "-nostdin",
            "-y",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(input)
        .args([
            "-vf",
            &format!("scale={width}:{height}:flags=lanczos"),
            "-frames:v",
            "1",
            "-c:v",
            "libwebp",
            "-lossless",
            "0",
            "-q:v",
            &quality.to_string(),
            "-compression_level",
            "4",
        ])
        .arg(output);
    let status = tokio::time::timeout(Duration::from_secs(60), cmd.status()).await??;
    if !status.success() {
        return Err(std::io::Error::other("FFmpeg libwebp"));
    }
    Ok(())
}
async fn video_sticker_encode(
    input: &Path,
    output: &Path,
    level: u8,
    dims: Option<(i32, i32)>,
    pix_fmt: &str,
    vp9_input: bool,
) -> std::io::Result<()> {
    let max_dim = scaled(level, 512, 64) & !1;
    let vf = match dims {
        Some((w, h)) => format!("scale={w}:{h}:flags=lanczos"),
        None => format!(
            "scale={max_dim}:{max_dim}:force_original_aspect_ratio=decrease,scale=trunc(iw/2)*2:trunc(ih/2)*2"
        ),
    };
    let crf = 63 - scaled(level, 33, 0);
    let mut cmd = ffmpeg()?;
    cmd.kill_on_drop(true).args([
        "-nostdin",
        "-y",
        "-loglevel",
        "error",
        "-protocol_whitelist",
        "file,pipe",
    ]);
    if vp9_input {
        cmd.args(["-c:v", "libvpx-vp9"]);
    }
    cmd.arg("-i")
        .arg(input)
        .args([
            "-t",
            "3",
            "-an",
            "-vf",
            &vf,
            "-r",
            &scaled(level, 30, 5).to_string(),
            "-c:v",
            "libvpx-vp9",
            "-pix_fmt",
            pix_fmt,
            "-auto-alt-ref",
            "0",
            "-deadline",
            "good",
            "-cpu-used",
            "5",
            "-row-mt",
            "1",
            "-threads",
            "2",
            "-crf",
            &crf.to_string(),
            "-b:v",
            &format!("{}k", scaled(level, 400, 15)),
            "-fs",
            &MAX.to_string(),
        ])
        .arg(output);
    let status = tokio::time::timeout(Duration::from_secs(180), cmd.status()).await??;
    if !status.success() {
        return Err(std::io::Error::other("FFmpeg libvpx-vp9"));
    }
    Ok(())
}
async fn video_sticker(
    input: &Path,
    output: &Path,
    level: u8,
    dims: Option<(i32, i32)>,
) -> std::io::Result<()> {
    if video_sticker_encode(input, output, level, dims, "yuva420p", true)
        .await
        .is_ok()
    {
        return Ok(());
    }
    video_sticker_encode(input, output, level, dims, "yuv420p", false).await
}
async fn video(input: &Path, output: &Path, level: u8) -> std::io::Result<()> {
    let width = scaled(level, 720, 120) & !1;
    let mut cmd = ffmpeg()?;
    cmd.kill_on_drop(true)
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(input)
        .args([
            "-vf",
            &format!("scale={width}:-2"),
            "-r",
            &scaled(level, 30, 5).to_string(),
            "-c:v",
            "libx264",
            "-threads",
            "2",
            "-preset",
            "veryfast",
            "-b:v",
            &format!("{}k", scaled(level, 1200, 30)),
            "-c:a",
            "aac",
            "-b:a",
            &format!("{}k", scaled(level, 96, 8)),
            "-ac",
            "1",
            "-ar",
            "16000",
            "-movflags",
            "+faststart",
            "-fs",
            &MAX.to_string(),
        ])
        .arg(output);
    let status = tokio::time::timeout(Duration::from_secs(180), cmd.status()).await??;
    if !status.success() {
        return Err(std::io::Error::other("FFmpeg"));
    }
    Ok(())
}
pub async fn run(ctx: Context<'_>) -> Reply {
    if ctx.cmd == "ffmpeg" {
        crate::native_deps::ensure(&["ffmpeg".into()])
            .await
            .map_err(std::io::Error::other)?;
        return Ok("<b>FFmpeg готов к работе.</b>".into());
    }
    let Some(reply) = ctx.msg.get_reply().await? else {
        return Ok("<b>Ответь на фото, видео или стикер.</b>".into());
    };
    let media = reply.media();
    if media
        .as_ref()
        .and_then(Media::size)
        .is_some_and(|n| n > MAX)
    {
        return Ok("<b>Файл слишком большой. Максимальный размер: 100 МБ.</b>".into());
    }
    let kind = match &media {
        Some(Media::Photo(_)) => Kind::Photo,
        Some(Media::Sticker(s)) if s.document.mime_type() == Some("image/webp") => {
            Kind::StaticSticker {
                alt: s.raw_attrs.alt.clone(),
            }
        }
        Some(Media::Sticker(s)) if s.document.mime_type() == Some("video/webm") => {
            Kind::VideoSticker {
                alt: s.raw_attrs.alt.clone(),
                resolution: s.document.resolution(),
                duration: s.document.duration().unwrap_or(1.0).clamp(0.1, 3.0),
            }
        }
        Some(Media::Document(d)) if d.mime_type().is_some_and(|m| m.starts_with("image/")) => {
            Kind::Photo
        }
        Some(Media::Document(d)) if d.mime_type().is_some_and(|m| m.starts_with("video/")) => {
            Kind::Video
        }
        _ => return Ok("<b>Этот тип медиа пока не поддерживается.</b>".into()),
    };
    let level = if ctx.args.is_empty() {
        25
    } else {
        ctx.args.parse::<u8>().unwrap_or(0)
    };
    if !(1..=50).contains(&level) {
        return Ok("<b>Уровень ухудшения должен быть от 1 до 50.</b>".into());
    }
    let _permit = SEMAPHORE
        .acquire()
        .await
        .map_err(|_| "Не удалось получить слот обработки")?;
    let dir = tempfile::tempdir()?;
    if matches!(kind, Kind::Video | Kind::VideoSticker { .. }) {
        crate::native_deps::ensure(&["ffmpeg".into()])
            .await
            .map_err(std::io::Error::other)?;
    }
    let input = dir.path().join("input");
    ctx.msg
        .edit(crate::rich::render("<b>Скачиваю медиа...</b>"))
        .await?;
    if !reply.download_media(&input).await? {
        return Ok("<b>Не удалось обработать медиа.</b>".into());
    }
    ctx.msg
        .edit(crate::rich::render("<b>Ухудшаю качество...</b>"))
        .await?;
    let ext = match &kind {
        Kind::Photo => "jpg",
        Kind::Video => "mp4",
        Kind::StaticSticker { .. } => "webp",
        Kind::VideoSticker { .. } => "webm",
    };
    let output = dir.path().join(format!("output.{ext}"));
    match &kind {
        Kind::Video => {
            if let Err(e) = video(&input, &output, level).await {
                eprintln!("FFmpeg: {e}");
                return Ok("<b>Не удалось обработать медиа. Проверь установку FFmpeg.</b>".into());
            }
        }
        Kind::VideoSticker { resolution, .. } => {
            let max_dim = scaled(level, 512, 64) & !1;
            let dims = resolution
                .filter(|&(w, h)| w > 0 && h > 0)
                .map(|(w, h)| fit_even(w as u32, h as u32, max_dim));
            if let Err(e) = video_sticker(&input, &output, level, dims).await {
                eprintln!("FFmpeg: {e}");
                return Ok("<b>Не удалось обработать медиа. Проверь установку FFmpeg.</b>".into());
            }
        }
        Kind::StaticSticker { .. } => {
            let mut used_ffmpeg = false;
            if crate::native_deps::command("ffmpeg").is_some() {
                let probe_in = input.clone();
                if let Ok(Ok((ow, oh))) =
                    tokio::task::spawn_blocking(move || image::image_dimensions(&probe_in)).await
                {
                    let (w, h) = scaled_dimensions(ow, oh, level, Some(512));
                    if webp_ffmpeg(&input, &output, w, h, level).await.is_ok()
                        && std::fs::metadata(&output).is_ok_and(|m| m.len() > 0)
                    {
                        used_ffmpeg = true;
                    }
                }
            }
            if !used_ffmpeg {
                let src = input.clone();
                let out = output.clone();
                tokio::task::spawn_blocking(move || -> image::ImageResult<()> {
                    let bytes = compress(&std::fs::read(src)?, level, true)?;
                    Ok(std::fs::write(out, bytes)?)
                })
                .await??;
            }
        }
        Kind::Photo => {
            let src = input.clone();
            let out = output.clone();
            tokio::task::spawn_blocking(move || -> image::ImageResult<()> {
                let bytes = compress(&std::fs::read(src)?, level, false)?;
                Ok(std::fs::write(out, bytes)?)
            })
            .await??;
        }
    }
    let file = ctx.client.upload_file(&output).await?;
    let message = match kind {
        Kind::Photo => InputMessage::new().photo(file),
        Kind::Video => InputMessage::new().mime_type("video/mp4").document(file),
        Kind::StaticSticker { alt } => {
            let probe_out = output.clone();
            let (w, h) = tokio::task::spawn_blocking(move || image::image_dimensions(&probe_out))
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or((512, 512));
            InputMessage::new().media(tl::types::InputMediaUploadedDocument {
                nosound_video: false,
                force_file: false,
                spoiler: false,
                file: file.raw,
                thumb: None,
                mime_type: "image/webp".into(),
                attributes: vec![
                    tl::types::DocumentAttributeSticker {
                        mask: false,
                        alt,
                        stickerset: tl::enums::InputStickerSet::Empty,
                        mask_coords: None,
                    }
                    .into(),
                    tl::types::DocumentAttributeImageSize {
                        w: w as i32,
                        h: h as i32,
                    }
                    .into(),
                    tl::types::DocumentAttributeFilename {
                        file_name: "sticker.webp".into(),
                    }
                    .into(),
                ],
                stickers: None,
                ttl_seconds: None,
                video_cover: None,
                video_timestamp: None,
            })
        }
        Kind::VideoSticker {
            alt,
            resolution,
            duration,
        } => {
            let max_dim = scaled(level, 512, 64) & !1;
            let (w, h) = resolution
                .filter(|&(w, h)| w > 0 && h > 0)
                .map(|(w, h)| fit_even(w as u32, h as u32, max_dim))
                .unwrap_or((max_dim as i32, max_dim as i32));
            InputMessage::new().media(tl::types::InputMediaUploadedDocument {
                nosound_video: false,
                force_file: false,
                spoiler: false,
                file: file.raw,
                thumb: None,
                mime_type: "video/webm".into(),
                attributes: vec![
                    tl::types::DocumentAttributeSticker {
                        mask: false,
                        alt,
                        stickerset: tl::enums::InputStickerSet::Empty,
                        mask_coords: None,
                    }
                    .into(),
                    tl::types::DocumentAttributeVideo {
                        round_message: false,
                        supports_streaming: false,
                        nosound: true,
                        duration,
                        w,
                        h,
                        preload_prefix_size: None,
                        video_start_ts: None,
                        video_codec: None,
                    }
                    .into(),
                    tl::types::DocumentAttributeFilename {
                        file_name: "sticker.webm".into(),
                    }
                    .into(),
                ],
                stickers: None,
                ttl_seconds: None,
                video_cover: None,
                video_timestamp: None,
            })
        }
    };
    reply.reply(message).await?;
    ctx.msg.delete().await?;
    Ok(String::new())
}
#[test]
fn image_levels() {
    let mut data = Cursor::new(Vec::new());
    image::RgbImage::new(400, 200)
        .write_to(&mut data, ImageFormat::Png)
        .unwrap();
    for (level, width) in [(1, 400), (50, 32)] {
        for webp in [false, true] {
            let out = compress(data.get_ref(), level, webp).unwrap();
            assert_eq!(image::load_from_memory(&out).unwrap().width(), width);
        }
    }
    assert_eq!(scaled_dimensions(1024, 512, 1, Some(512)), (512, 256));
    assert_eq!(fit_even(512, 256, 64), (64, 32));
    assert_eq!(fit_even(513, 255, 512), (512, 254));
    assert_eq!(SEMAPHORE.available_permits(), 2);
}

#[tokio::test]
#[ignore = "Requires FFmpeg with libx264"]
async fn video_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("input.mp4");
    let dst = tmp.path().join("output.mp4");
    assert!(
        ffmpeg()
            .unwrap()
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=1:size=160x120:rate=15",
                "-c:v",
                "libx264",
                "-threads",
                "1"
            ])
            .arg(&src)
            .status()
            .await
            .unwrap()
            .success()
    );
    video(&src, &dst, 50).await.unwrap();
    assert!(
        ffmpeg()
            .unwrap()
            .args(["-v", "error", "-i"])
            .arg(dst)
            .args(["-f", "null", "-"])
            .status()
            .await
            .unwrap()
            .success()
    );
}
