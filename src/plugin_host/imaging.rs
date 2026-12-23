//! Sandboxed Pillow-compatible host imaging adapter backed by the `image` crate.

use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use image::{
    DynamicImage, GenericImageView, GrayAlphaImage, GrayImage, ImageDecoder, ImageFormat,
    ImageReader, Limits, Luma, LumaA, Rgb, RgbImage, Rgba, RgbaImage,
    codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
    imageops::FilterType,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Cursor, Read, Write},
    path::{Path, PathBuf},
};

const MAX_OPEN_IMAGES: usize = 16;
const MAX_DIM: u32 = 4096;
const MAX_PIXELS: u64 = 16_777_216;
const MAX_IO_BYTES: usize = 16 * 1024 * 1024;
const MAX_B64_LEN: usize = (MAX_IO_BYTES / 3 + 1) * 4 + 16;
const MAX_DECODE_ALLOC: u64 = 128 * 1024 * 1024;
const MAX_BLUR_RADIUS: f32 = 50.0;
const MAX_LINE_WIDTH: u32 = 64;
const MAX_POLYGON_VERTICES: usize = 256;
const MAX_DRAW_POINTS: usize = 4096;

#[derive(Default)]
pub(crate) struct ImageStore {
    images: BTreeMap<usize, DynamicImage>,
    next_id: usize,
}

impl ImageStore {
    fn ensure_capacity(&self) -> Result<(), String> {
        if self.images.len() >= MAX_OPEN_IMAGES {
            return Err(format!(
                "Image limit reached: at most {MAX_OPEN_IMAGES} open images allowed"
            ));
        }
        Ok(())
    }

    fn insert(&mut self, img: DynamicImage) -> Result<usize, String> {
        self.ensure_capacity()?;
        validate_dimensions(img.width(), img.height())?;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| "Image handle counter overflow".to_string())?;
        let id = self.next_id;
        self.images.insert(id, img);
        Ok(id)
    }

    fn get(&self, id: usize) -> Result<&DynamicImage, String> {
        self.images
            .get(&id)
            .ok_or_else(|| format!("Unknown image id: {id}"))
    }

    fn get_mut(&mut self, id: usize) -> Result<&mut DynamicImage, String> {
        self.images
            .get_mut(&id)
            .ok_or_else(|| format!("Unknown image id: {id}"))
    }
}

pub(super) fn dispatch(
    store: &mut ImageStore,
    files: &mut BTreeMap<String, (PathBuf, String)>,
    temp_dir: &mut Option<tempfile::TempDir>,
    req: &Value,
) -> Result<Value, String> {
    let action = req["action"].as_str().ok_or("Missing imaging action")?;
    match action {
        "open" => op_open(store, files, req),
        "new" => op_new(store, req),
        "convert" => op_convert(store, req),
        "resize" => op_resize(store, req),
        "thumbnail" => op_thumbnail(store, req),
        "crop" => op_crop(store, req),
        "rotate" => op_rotate(store, req),
        "transpose" => op_transpose(store, req),
        "paste" => op_paste(store, req),
        "composite" => op_composite(store, req),
        "alpha_composite" => op_alpha_composite(store, req),
        "blur" => op_blur(store, req),
        "fit" => op_fit(store, req),
        "draw" => op_draw(store, req),
        "getpixel" => op_getpixel(store, req),
        "putpixel" => op_putpixel(store, req),
        "copy" => op_copy(store, req),
        "save" => op_save(store, files, temp_dir, req),
        "close" => op_close(store, req),
        _ => Err(format!("Unsupported imaging action: {action}")),
    }
}

fn validate_dimensions(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("Image dimensions must be positive".into());
    }
    if w > MAX_DIM || h > MAX_DIM {
        return Err(format!(
            "Image dimensions {w}x{h} exceed maximum {MAX_DIM}x{MAX_DIM}"
        ));
    }
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_PIXELS {
        return Err(format!(
            "Image pixel count {pixels} exceeds maximum {MAX_PIXELS}"
        ));
    }
    Ok(())
}

fn validate_token(tok: &str) -> Result<(), String> {
    if tok.is_empty()
        || tok.len() > 128
        || tok.contains('/')
        || tok.contains('\\')
        || tok.contains("..")
        || tok.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err("Invalid file token".into());
    }
    Ok(())
}

fn ensure_temp_dir(temp_dir: &mut Option<tempfile::TempDir>) -> Result<&Path, String> {
    if temp_dir.is_none() {
        *temp_dir = Some(tempfile::tempdir().map_err(|e| e.to_string())?);
    }
    Ok(temp_dir.as_ref().unwrap().path())
}

fn mode_str(img: &DynamicImage) -> &'static str {
    match img {
        DynamicImage::ImageLuma8(_) | DynamicImage::ImageLuma16(_) => "L",
        DynamicImage::ImageLumaA8(_) | DynamicImage::ImageLumaA16(_) => "LA",
        DynamicImage::ImageRgb8(_) | DynamicImage::ImageRgb16(_) | DynamicImage::ImageRgb32F(_) => {
            "RGB"
        }
        DynamicImage::ImageRgba8(_)
        | DynamicImage::ImageRgba16(_)
        | DynamicImage::ImageRgba32F(_) => "RGBA",
        _ => "RGBA",
    }
}

fn normalize_image(img: DynamicImage) -> DynamicImage {
    match img {
        DynamicImage::ImageLuma8(_)
        | DynamicImage::ImageLumaA8(_)
        | DynamicImage::ImageRgb8(_)
        | DynamicImage::ImageRgba8(_) => img,
        DynamicImage::ImageLuma16(_) => DynamicImage::ImageLuma8(img.to_luma8()),
        DynamicImage::ImageLumaA16(_) => DynamicImage::ImageLumaA8(img.to_luma_alpha8()),
        DynamicImage::ImageRgb16(_) | DynamicImage::ImageRgb32F(_) => {
            DynamicImage::ImageRgb8(img.to_rgb8())
        }
        _ => DynamicImage::ImageRgba8(img.to_rgba8()),
    }
}

fn image_info(id: usize, img: &DynamicImage) -> Value {
    json!({
        "id": id,
        "width": img.width(),
        "height": img.height(),
        "mode": mode_str(img),
    })
}

fn req_id(req: &Value, key: &str) -> Result<usize, String> {
    let val = req
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("Missing or invalid {key}"))?;
    usize::try_from(val).map_err(|_| format!("Invalid {key}"))
}

fn opt_id(req: &Value, key: &str) -> Result<Option<usize>, String> {
    match req.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let val = v.as_u64().ok_or_else(|| format!("Invalid {key}"))?;
            usize::try_from(val)
                .map(Some)
                .map_err(|_| format!("Invalid {key}"))
        }
    }
}

fn parse_dim(v: &Value) -> Result<u32, String> {
    let n = if let Some(u) = v.as_u64() {
        u
    } else if let Some(i) = v.as_i64() {
        if i <= 0 {
            return Err("Image dimensions must be positive".into());
        }
        i as u64
    } else if let Some(f) = v.as_f64()
        && f.is_finite()
        && f.fract() == 0.0
        && f >= 1.0
        && f <= f64::from(u32::MAX)
    {
        f as u64
    } else {
        return Err("Invalid image dimension".into());
    };
    u32::try_from(n).map_err(|_| "Image dimension overflow".to_string())
}

fn parse_size(v: &Value) -> Result<(u32, u32), String> {
    let arr = v.as_array().ok_or("Expected [width, height] size array")?;
    if arr.len() != 2 {
        return Err("Size must have exactly 2 elements".into());
    }
    let w = parse_dim(&arr[0])?;
    let h = parse_dim(&arr[1])?;
    validate_dimensions(w, h)?;
    Ok((w, h))
}

fn parse_i64(v: &Value) -> Result<i64, String> {
    if let Some(i) = v.as_i64() {
        return Ok(i);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).map_err(|_| "Coordinate out of range".to_string());
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f >= (i64::MIN as f64)
        && f <= (i64::MAX as f64)
    {
        return Ok(f.round() as i64);
    }
    Err("Expected integer coordinate".into())
}

fn parse_f64(v: &Value) -> Result<f64, String> {
    let f = v.as_f64().ok_or("Expected numeric value")?;
    if !f.is_finite() {
        return Err("Expected finite number".into());
    }
    Ok(f)
}

fn parse_xy_i64(v: &Value) -> Result<(i64, i64), String> {
    let arr = v.as_array().ok_or("Expected [x, y] coordinate array")?;
    if arr.len() != 2 {
        return Err("Expected 2-element [x, y] coordinate".into());
    }
    Ok((parse_i64(&arr[0])?, parse_i64(&arr[1])?))
}

fn parse_box_i64(v: &Value) -> Result<(i64, i64, i64, i64), String> {
    let arr = v.as_array().ok_or("Expected [l, t, r, b] box array")?;
    if arr.len() != 4 {
        return Err("Box must have exactly 4 elements".into());
    }
    Ok((
        parse_i64(&arr[0])?,
        parse_i64(&arr[1])?,
        parse_i64(&arr[2])?,
        parse_i64(&arr[3])?,
    ))
}

fn parse_points(v: &Value, max_points: usize) -> Result<Vec<(f64, f64)>, String> {
    let arr = v.as_array().ok_or("Expected xy coordinate array")?;
    if arr.is_empty() {
        return Ok(Vec::new());
    }
    if arr[0].is_array() {
        if arr.len() > max_points {
            return Err(format!("Too many points: maximum {max_points} allowed"));
        }
        let mut pts = Vec::with_capacity(arr.len());
        for item in arr {
            let pair = item.as_array().ok_or("Expected [x, y] point pair")?;
            if pair.len() != 2 {
                return Err("Each point must have exactly 2 coordinates".into());
            }
            pts.push((parse_f64(&pair[0])?, parse_f64(&pair[1])?));
        }
        Ok(pts)
    } else {
        if arr.len() % 2 != 0 {
            return Err("Flat xy array must have an even number of coordinates".into());
        }
        let count = arr.len() / 2;
        if count > max_points {
            return Err(format!("Too many points: maximum {max_points} allowed"));
        }
        let mut pts = Vec::with_capacity(count);
        for chunk in arr.chunks_exact(2) {
            pts.push((parse_f64(&chunk[0])?, parse_f64(&chunk[1])?));
        }
        Ok(pts)
    }
}

fn parse_box_f64(v: &Value) -> Result<(f64, f64, f64, f64), String> {
    let pts = parse_points(v, 2)?;
    if pts.len() != 2 {
        return Err("Expected box with 2 points or 4 coordinates".into());
    }
    let (x0, y0) = pts[0];
    let (x1, y1) = pts[1];
    Ok((x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)))
}

fn parse_resample(v: Option<&Value>, default: FilterType) -> Result<FilterType, String> {
    match v {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => match n.as_i64() {
            Some(0) => Ok(FilterType::Nearest),
            Some(1) => Ok(FilterType::Lanczos3),
            Some(2) | Some(4) | Some(5) => Ok(FilterType::Triangle),
            Some(3) => Ok(FilterType::CatmullRom),
            _ => Err("Unsupported resample filter".into()),
        },
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "nearest" => Ok(FilterType::Nearest),
            "lanczos" | "lanczos3" | "antialias" => Ok(FilterType::Lanczos3),
            "bilinear" | "linear" | "triangle" | "box" | "hamming" => Ok(FilterType::Triangle),
            "bicubic" | "cubic" | "catmullrom" => Ok(FilterType::CatmullRom),
            _ => Err(format!("Unsupported resample filter: {s}")),
        },
        _ => Err("Invalid resample filter".into()),
    }
}

fn parse_u8_channel(v: &Value) -> Result<u8, String> {
    if let Some(i) = v.as_i64() {
        return u8::try_from(i).map_err(|_| "Color channel out of range 0..=255".to_string());
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f >= 0.0
        && f <= 255.0
    {
        return Ok(f.round() as u8);
    }
    Err("Invalid color channel value".into())
}

fn parse_hex_nibble(b: u8) -> Result<u8, String> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err("Invalid hex color digit".into()),
    }
}

fn parse_hex_byte(hi: u8, lo: u8) -> Result<u8, String> {
    Ok((parse_hex_nibble(hi)? << 4) | parse_hex_nibble(lo)?)
}

fn parse_color_string(s: &str) -> Result<[u8; 4], String> {
    let trimmed = s.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        let b = hex.as_bytes();
        return match b.len() {
            3 => Ok([
                parse_hex_nibble(b[0])? * 17,
                parse_hex_nibble(b[1])? * 17,
                parse_hex_nibble(b[2])? * 17,
                255,
            ]),
            4 => Ok([
                parse_hex_nibble(b[0])? * 17,
                parse_hex_nibble(b[1])? * 17,
                parse_hex_nibble(b[2])? * 17,
                parse_hex_nibble(b[3])? * 17,
            ]),
            6 => Ok([
                parse_hex_byte(b[0], b[1])?,
                parse_hex_byte(b[2], b[3])?,
                parse_hex_byte(b[4], b[5])?,
                255,
            ]),
            8 => Ok([
                parse_hex_byte(b[0], b[1])?,
                parse_hex_byte(b[2], b[3])?,
                parse_hex_byte(b[4], b[5])?,
                parse_hex_byte(b[6], b[7])?,
            ]),
            _ => Err(format!("Invalid hex color: {trimmed}")),
        };
    }

    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "black" => Ok([0, 0, 0, 255]),
        "white" => Ok([255, 255, 255, 255]),
        "red" => Ok([255, 0, 0, 255]),
        "green" => Ok([0, 128, 0, 255]),
        "lime" => Ok([0, 255, 0, 255]),
        "blue" => Ok([0, 0, 255, 255]),
        "yellow" => Ok([255, 255, 0, 255]),
        "cyan" | "aqua" => Ok([0, 255, 255, 255]),
        "magenta" | "fuchsia" => Ok([255, 0, 255, 255]),
        "gray" | "grey" => Ok([128, 128, 128, 255]),
        "silver" => Ok([192, 192, 192, 255]),
        "orange" => Ok([255, 165, 0, 255]),
        "purple" => Ok([128, 0, 128, 255]),
        "pink" => Ok([255, 192, 203, 255]),
        "navy" => Ok([0, 0, 128, 255]),
        "teal" => Ok([0, 128, 128, 255]),
        "maroon" => Ok([128, 0, 0, 255]),
        "olive" => Ok([128, 128, 0, 255]),
        "transparent" => Ok([0, 0, 0, 0]),
        _ => Err(format!("Unknown color name: {trimmed}")),
    }
}

fn parse_color(v: &Value, mode: &str) -> Result<[u8; 4], String> {
    match v {
        Value::Number(_) => {
            let ch = parse_u8_channel(v)?;
            if ch == 0 && matches!(mode, "RGBA" | "LA") {
                Ok([0, 0, 0, 0])
            } else {
                Ok([ch, ch, ch, 255])
            }
        }
        Value::Array(arr) => match arr.len() {
            1 => {
                let l = parse_u8_channel(&arr[0])?;
                Ok([l, l, l, 255])
            }
            2 => {
                let l = parse_u8_channel(&arr[0])?;
                let a = parse_u8_channel(&arr[1])?;
                Ok([l, l, l, a])
            }
            3 => Ok([
                parse_u8_channel(&arr[0])?,
                parse_u8_channel(&arr[1])?,
                parse_u8_channel(&arr[2])?,
                255,
            ]),
            4 => Ok([
                parse_u8_channel(&arr[0])?,
                parse_u8_channel(&arr[1])?,
                parse_u8_channel(&arr[2])?,
                parse_u8_channel(&arr[3])?,
            ]),
            _ => Err("Color array must have 1, 2, 3, or 4 elements".into()),
        },
        Value::String(s) => parse_color_string(s),
        _ => Err("Invalid color value".into()),
    }
}

fn parse_opt_color(v: Option<&Value>, mode: &str) -> Result<Option<[u8; 4]>, String> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(val) => parse_color(val, mode).map(Some),
    }
}

#[inline]
fn rgb_to_luma(r: u8, g: u8, b: u8) -> u8 {
    ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) + 500) / 1000) as u8
}

#[inline]
fn blend_channel(src: u8, dst: u8, alpha: u8) -> u8 {
    let a = u32::from(alpha);
    ((u32::from(src) * a + u32::from(dst) * (255 - a) + 127) / 255) as u8
}

#[inline]
fn blend_porter_duff_over(dst: [u8; 4], src: [u8; 4]) -> [u8; 4] {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return src;
    }
    let da = u32::from(dst[3]);
    if da == 0 {
        return src;
    }
    let inv_sa = 255 - sa;
    let out_a_num = sa * 255 + da * inv_sa;
    if out_a_num == 0 {
        return [0, 0, 0, 0];
    }
    let out_a = ((out_a_num + 127) / 255) as u8;
    let blend_c = |sc: u8, dc: u8| -> u8 {
        ((u32::from(sc) * sa * 255 + u32::from(dc) * da * inv_sa + out_a_num / 2) / out_a_num) as u8
    };
    [
        blend_c(src[0], dst[0]),
        blend_c(src[1], dst[1]),
        blend_c(src[2], dst[2]),
        out_a,
    ]
}

#[inline]
fn blend_porter_duff_la(dst: [u8; 2], src_l: u8, src_a: u8) -> [u8; 2] {
    let sa = u32::from(src_a);
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return [src_l, 255];
    }
    let da = u32::from(dst[1]);
    if da == 0 {
        return [src_l, src_a];
    }
    let inv_sa = 255 - sa;
    let out_a_num = sa * 255 + da * inv_sa;
    if out_a_num == 0 {
        return [0, 0];
    }
    let out_a = ((out_a_num + 127) / 255) as u8;
    let out_l = ((u32::from(src_l) * sa * 255 + u32::from(dst[0]) * da * inv_sa + out_a_num / 2)
        / out_a_num) as u8;
    [out_l, out_a]
}

fn new_filled_image(mode: &str, w: u32, h: u32, rgba: [u8; 4]) -> Result<DynamicImage, String> {
    validate_dimensions(w, h)?;
    match mode {
        "RGB" => Ok(DynamicImage::ImageRgb8(RgbImage::from_pixel(
            w,
            h,
            Rgb([rgba[0], rgba[1], rgba[2]]),
        ))),
        "RGBA" => Ok(DynamicImage::ImageRgba8(RgbaImage::from_pixel(
            w,
            h,
            Rgba(rgba),
        ))),
        "L" => Ok(DynamicImage::ImageLuma8(GrayImage::from_pixel(
            w,
            h,
            Luma([rgb_to_luma(rgba[0], rgba[1], rgba[2])]),
        ))),
        "LA" => Ok(DynamicImage::ImageLumaA8(GrayAlphaImage::from_pixel(
            w,
            h,
            LumaA([rgb_to_luma(rgba[0], rgba[1], rgba[2]), rgba[3]]),
        ))),
        _ => Err(format!("Unsupported image mode: {mode}")),
    }
}

fn get_rgba_pixel(img: &DynamicImage, x: u32, y: u32) -> [u8; 4] {
    match img {
        DynamicImage::ImageLuma8(p) => {
            let l = p.get_pixel(x, y)[0];
            [l, l, l, 255]
        }
        DynamicImage::ImageLumaA8(p) => {
            let px = p.get_pixel(x, y);
            [px[0], px[0], px[0], px[1]]
        }
        DynamicImage::ImageRgb8(p) => {
            let px = p.get_pixel(x, y);
            [px[0], px[1], px[2], 255]
        }
        DynamicImage::ImageRgba8(p) => p.get_pixel(x, y).0,
        _ => img.get_pixel(x, y).0,
    }
}

fn validate_mask(mask: &DynamicImage) -> Result<(), String> {
    match mask {
        DynamicImage::ImageLuma8(_)
        | DynamicImage::ImageLumaA8(_)
        | DynamicImage::ImageRgba8(_) => Ok(()),
        _ => Err("Mask image must have mode L, LA, or RGBA".into()),
    }
}

#[inline]
fn mask_alpha(mask: &DynamicImage, x: u32, y: u32) -> u8 {
    match mask {
        DynamicImage::ImageLuma8(p) => p.get_pixel(x, y)[0],
        DynamicImage::ImageLumaA8(p) => p.get_pixel(x, y)[1],
        DynamicImage::ImageRgba8(p) => p.get_pixel(x, y)[3],
        _ => 255,
    }
}

fn op_open(
    store: &mut ImageStore,
    files: &BTreeMap<String, (PathBuf, String)>,
    req: &Value,
) -> Result<Value, String> {
    store.ensure_capacity()?;
    let bytes = if let Some(b64) = req["bytes_b64"].as_str() {
        if b64.len() > MAX_B64_LEN {
            return Err("Image input exceeds 16 MiB limit".into());
        }
        let decoded = B64
            .decode(b64)
            .map_err(|e| format!("Invalid base64: {e}"))?;
        if decoded.len() > MAX_IO_BYTES {
            return Err("Image input exceeds 16 MiB limit".into());
        }
        decoded
    } else if let Some(tok) = req["token"].as_str() {
        let (path, _) = files.get(tok).ok_or("FileNotFoundError")?;
        let meta = path.symlink_metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("Invalid image input file".into());
        }
        if meta.len() > MAX_IO_BYTES as u64 {
            return Err("Image input exceeds 16 MiB limit".into());
        }
        let file = File::open(path).map_err(|e| e.to_string())?;
        let mut buf = Vec::with_capacity((meta.len() as usize).min(MAX_IO_BYTES));
        file.take(MAX_IO_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(|e| e.to_string())?;
        if buf.len() > MAX_IO_BYTES {
            return Err("Image input exceeds 16 MiB limit".into());
        }
        buf
    } else {
        return Err("Missing bytes_b64 or token".into());
    };

    let mut reader = ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let format = reader.format();
    let fmt_str = match format {
        Some(ImageFormat::Png) => "PNG",
        Some(ImageFormat::Jpeg) => "JPEG",
        Some(ImageFormat::WebP) => "WEBP",
        _ => return Err("Unsupported or unrecognized image format".into()),
    };

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DIM);
    limits.max_image_height = Some(MAX_DIM);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);

    let decoder = reader.into_decoder().map_err(|e| e.to_string())?;
    let (w, h) = decoder.dimensions();
    validate_dimensions(w, h)?;
    if decoder.total_bytes() > MAX_DECODE_ALLOC {
        return Err("Decoded image exceeds memory limit".into());
    }
    let img = normalize_image(DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?);
    let id = store.insert(img)?;
    let img = store.get(id)?;
    Ok(json!({
        "id": id,
        "width": img.width(),
        "height": img.height(),
        "mode": mode_str(img),
        "format": fmt_str,
    }))
}

fn op_new(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let mode = req["mode"].as_str().ok_or("Missing mode")?;
    let (w, h) = parse_size(&req["size"])?;
    let rgba = match parse_opt_color(req.get("color"), mode)? {
        Some(c) => c,
        None => match mode {
            "RGBA" | "LA" => [0, 0, 0, 0],
            _ => [0, 0, 0, 255],
        },
    };
    let img = new_filled_image(mode, w, h, rgba)?;
    let id = store.insert(img)?;
    Ok(image_info(id, store.get(id)?))
}

fn op_convert(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let mode = req["mode"].as_str().ok_or("Missing mode")?;
    let img = store.get(id)?;
    let converted = match mode {
        "RGB" => DynamicImage::ImageRgb8(img.to_rgb8()),
        "RGBA" => DynamicImage::ImageRgba8(img.to_rgba8()),
        "L" => DynamicImage::ImageLuma8(img.to_luma8()),
        "LA" => DynamicImage::ImageLumaA8(img.to_luma_alpha8()),
        _ => return Err(format!("Unsupported image mode: {mode}")),
    };
    let new_id = store.insert(converted)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

fn op_resize(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let (w, h) = parse_size(&req["size"])?;
    let filter = parse_resample(req.get("resample"), FilterType::CatmullRom)?;
    let resized = store.get(id)?.resize_exact(w, h, filter);
    let new_id = store.insert(resized)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

fn op_thumbnail(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let (max_w, max_h) = parse_size(&req["size"])?;
    let filter = parse_resample(req.get("resample"), FilterType::Lanczos3)?;
    let img = store.get(id)?;
    let (cur_w, cur_h) = img.dimensions();
    if cur_w > max_w || cur_h > max_h {
        let ratio = (f64::from(max_w) / f64::from(cur_w)).min(f64::from(max_h) / f64::from(cur_h));
        let new_w = ((f64::from(cur_w) * ratio).round() as u32).clamp(1, max_w);
        let new_h = ((f64::from(cur_h) * ratio).round() as u32).clamp(1, max_h);
        let resized = img.resize_exact(new_w, new_h, filter);
        *store.get_mut(id)? = resized;
    }
    Ok(image_info(id, store.get(id)?))
}

fn op_crop(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let (l, t, r, b) = parse_box_i64(&req["box"])?;
    if r <= l || b <= t {
        return Err("Invalid crop box: right must exceed left and bottom must exceed top".into());
    }
    let out_w = r
        .checked_sub(l)
        .and_then(|d| u32::try_from(d).ok())
        .ok_or("Crop width overflow")?;
    let out_h = b
        .checked_sub(t)
        .and_then(|d| u32::try_from(d).ok())
        .ok_or("Crop height overflow")?;
    validate_dimensions(out_w, out_h)?;

    let img = store.get(id)?;
    let (src_w, src_h) = img.dimensions();
    let cropped = if l >= 0 && t >= 0 && r <= i64::from(src_w) && b <= i64::from(src_h) {
        img.crop_imm(l as u32, t as u32, out_w, out_h)
    } else {
        let mut canvas = new_filled_image(mode_str(img), out_w, out_h, [0, 0, 0, 0])?;
        blit_overwrite(&mut canvas, img, l.saturating_neg(), t.saturating_neg());
        canvas
    };
    let new_id = store.insert(cropped)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

fn clip_region(
    dst_w: u32,
    dst_h: u32,
    src_w: u32,
    src_h: u32,
    offset_x: i64,
    offset_y: i64,
) -> Option<(u32, u32, u32, u32, u32, u32)> {
    let start_sx = if offset_x < 0 {
        let neg = offset_x.unsigned_abs();
        if neg >= u64::from(src_w) {
            return None;
        }
        neg as u32
    } else {
        0
    };
    let start_sy = if offset_y < 0 {
        let neg = offset_y.unsigned_abs();
        if neg >= u64::from(src_h) {
            return None;
        }
        neg as u32
    } else {
        0
    };
    let start_dx = if offset_x > 0 {
        if offset_x >= i64::from(dst_w) {
            return None;
        }
        offset_x as u32
    } else {
        0
    };
    let start_dy = if offset_y > 0 {
        if offset_y >= i64::from(dst_h) {
            return None;
        }
        offset_y as u32
    } else {
        0
    };
    let end_dx = offset_x
        .saturating_add(i64::from(src_w))
        .min(i64::from(dst_w));
    let end_dy = offset_y
        .saturating_add(i64::from(src_h))
        .min(i64::from(dst_h));
    if i64::from(start_dx) >= end_dx || i64::from(start_dy) >= end_dy {
        return None;
    }
    let copy_w = (end_dx - i64::from(start_dx)) as u32;
    let copy_h = (end_dy - i64::from(start_dy)) as u32;
    Some((start_sx, start_sy, start_dx, start_dy, copy_w, copy_h))
}

fn blit_overwrite(dst: &mut DynamicImage, src: &DynamicImage, offset_x: i64, offset_y: i64) {
    let (dw, dh) = dst.dimensions();
    let (sw, sh) = src.dimensions();
    let Some((start_sx, start_sy, start_dx, start_dy, copy_w, copy_h)) =
        clip_region(dw, dh, sw, sh, offset_x, offset_y)
    else {
        return;
    };
    for dy in 0..copy_h {
        let sy = start_sy + dy;
        let ty = start_dy + dy;
        for dx in 0..copy_w {
            let sx = start_sx + dx;
            let tx = start_dx + dx;
            let px = get_rgba_pixel(src, sx, sy);
            put_rgba_pixel(dst, tx, ty, px);
        }
    }
}

fn put_rgba_pixel(dst: &mut DynamicImage, x: u32, y: u32, px: [u8; 4]) {
    match dst {
        DynamicImage::ImageLuma8(p) => p.put_pixel(x, y, Luma([rgb_to_luma(px[0], px[1], px[2])])),
        DynamicImage::ImageLumaA8(p) => {
            p.put_pixel(x, y, LumaA([rgb_to_luma(px[0], px[1], px[2]), px[3]]))
        }
        DynamicImage::ImageRgb8(p) => p.put_pixel(x, y, Rgb([px[0], px[1], px[2]])),
        DynamicImage::ImageRgba8(p) => p.put_pixel(x, y, Rgba(px)),
        _ => {}
    }
}

fn rotate_buffer<const N: usize, const HAS_ALPHA: bool>(
    src: &[u8],
    w: u32,
    h: u32,
    out_w: u32,
    out_h: u32,
    cos: f64,
    sin: f64,
    bilinear: bool,
    fill: [u8; N],
) -> Vec<u8> {
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * N];
    let src_cx = f64::from(w) * 0.5;
    let src_cy = f64::from(h) * 0.5;
    let dst_cx = f64::from(out_w) * 0.5;
    let dst_cy = f64::from(out_h) * 0.5;
    let wi = i64::from(w);
    let hi = i64::from(h);
    let wf = f64::from(w);
    let hf = f64::from(h);

    let sample = |x: i64, y: i64| -> [u8; N] {
        if x < 0 || y < 0 || x >= wi || y >= hi {
            fill
        } else {
            let idx = ((y as usize) * (w as usize) + (x as usize)) * N;
            let mut px = [0u8; N];
            px.copy_from_slice(&src[idx..idx + N]);
            px
        }
    };

    for oy in 0..out_h {
        let dy = (f64::from(oy) + 0.5) - dst_cy;
        for ox in 0..out_w {
            let dx = (f64::from(ox) + 0.5) - dst_cx;
            let sx = dx * cos - dy * sin + src_cx - 0.5;
            let sy = dx * sin + dy * cos + src_cy - 0.5;
            let px = if !bilinear {
                let ix = sx.round() as i64;
                let iy = sy.round() as i64;
                sample(ix, iy)
            } else if sx < -0.5 || sy < -0.5 || sx > wf - 0.5 || sy > hf - 0.5 {
                fill
            } else {
                let x0 = sx.floor() as i64;
                let y0 = sy.floor() as i64;
                let fx = sx - x0 as f64;
                let fy = sy - y0 as f64;
                let p00 = sample(x0, y0);
                let p10 = sample(x0 + 1, y0);
                let p01 = sample(x0, y0 + 1);
                let p11 = sample(x0 + 1, y0 + 1);
                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;
                let mut acc = [0u8; N];
                if HAS_ALPHA {
                    let a_idx = N - 1;
                    let a00 = f64::from(p00[a_idx]) * w00;
                    let a10 = f64::from(p10[a_idx]) * w10;
                    let a01 = f64::from(p01[a_idx]) * w01;
                    let a11 = f64::from(p11[a_idx]) * w11;
                    let sum_a = a00 + a10 + a01 + a11;
                    if sum_a > 1e-6 {
                        for c in 0..a_idx {
                            let v = (f64::from(p00[c]) * a00
                                + f64::from(p10[c]) * a10
                                + f64::from(p01[c]) * a01
                                + f64::from(p11[c]) * a11)
                                / sum_a;
                            acc[c] = v.round().clamp(0.0, 255.0) as u8;
                        }
                        acc[a_idx] = sum_a.round().clamp(0.0, 255.0) as u8;
                    }
                } else {
                    for c in 0..N {
                        let v = f64::from(p00[c]) * w00
                            + f64::from(p10[c]) * w10
                            + f64::from(p01[c]) * w01
                            + f64::from(p11[c]) * w11;
                        acc[c] = v.round().clamp(0.0, 255.0) as u8;
                    }
                }
                acc
            };
            let dst_idx = ((oy as usize) * (out_w as usize) + (ox as usize)) * N;
            out[dst_idx..dst_idx + N].copy_from_slice(&px);
        }
    }
    out
}

fn op_rotate(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let angle = parse_f64(&req["angle"])?;
    let expand = req["expand"].as_bool().unwrap_or(false);
    let resample = parse_resample(req.get("resample"), FilterType::Triangle)?;
    let bilinear = resample != FilterType::Nearest;

    let img = store.get(id)?;
    let mode = mode_str(img);
    let fill_rgba = match parse_opt_color(req.get("fillcolor"), mode)? {
        Some(c) => c,
        None => match mode {
            "RGBA" | "LA" => [0, 0, 0, 0],
            _ => [0, 0, 0, 255],
        },
    };
    let (w, h) = img.dimensions();
    let norm = angle.rem_euclid(360.0);

    let rotated = if norm < 1e-9 || (360.0 - norm).abs() < 1e-9 {
        img.clone()
    } else if (norm - 180.0).abs() < 1e-9 {
        img.rotate180()
    } else if (norm - 90.0).abs() < 1e-9 {
        // PIL rotates counter-clockwise: 90 deg CCW == image::rotate270 (270 deg CW).
        let rot = img.rotate270();
        if expand || w == h {
            rot
        } else {
            let mut canvas = new_filled_image(mode, w, h, fill_rgba)?;
            let ox = (i64::from(w) - i64::from(rot.width())) / 2;
            let oy = (i64::from(h) - i64::from(rot.height())) / 2;
            blit_overwrite(&mut canvas, &rot, ox, oy);
            canvas
        }
    } else if (norm - 270.0).abs() < 1e-9 {
        // 270 deg CCW == 90 deg CW == image::rotate90.
        let rot = img.rotate90();
        if expand || w == h {
            rot
        } else {
            let mut canvas = new_filled_image(mode, w, h, fill_rgba)?;
            let ox = (i64::from(w) - i64::from(rot.width())) / 2;
            let oy = (i64::from(h) - i64::from(rot.height())) / 2;
            blit_overwrite(&mut canvas, &rot, ox, oy);
            canvas
        }
    } else {
        let rad = norm.to_radians();
        let cos = rad.cos();
        let sin = rad.sin();
        let (out_w, out_h) = if expand {
            let ow = (f64::from(w) * cos.abs() + f64::from(h) * sin.abs())
                .ceil()
                .max(1.0);
            let oh = (f64::from(w) * sin.abs() + f64::from(h) * cos.abs())
                .ceil()
                .max(1.0);
            if ow > f64::from(MAX_DIM) || oh > f64::from(MAX_DIM) {
                return Err(format!(
                    "Rotated image dimensions {}x{} exceed maximum {MAX_DIM}x{MAX_DIM}",
                    ow as u64, oh as u64
                ));
            }
            (ow as u32, oh as u32)
        } else {
            (w, h)
        };
        validate_dimensions(out_w, out_h)?;

        match img {
            DynamicImage::ImageLuma8(buf) => {
                let fill = [rgb_to_luma(fill_rgba[0], fill_rgba[1], fill_rgba[2])];
                let raw = rotate_buffer::<1, false>(
                    buf.as_raw(),
                    w,
                    h,
                    out_w,
                    out_h,
                    cos,
                    sin,
                    bilinear,
                    fill,
                );
                DynamicImage::ImageLuma8(GrayImage::from_raw(out_w, out_h, raw).unwrap())
            }
            DynamicImage::ImageLumaA8(buf) => {
                let fill = [
                    rgb_to_luma(fill_rgba[0], fill_rgba[1], fill_rgba[2]),
                    fill_rgba[3],
                ];
                let raw = rotate_buffer::<2, true>(
                    buf.as_raw(),
                    w,
                    h,
                    out_w,
                    out_h,
                    cos,
                    sin,
                    bilinear,
                    fill,
                );
                DynamicImage::ImageLumaA8(GrayAlphaImage::from_raw(out_w, out_h, raw).unwrap())
            }
            DynamicImage::ImageRgb8(buf) => {
                let fill = [fill_rgba[0], fill_rgba[1], fill_rgba[2]];
                let raw = rotate_buffer::<3, false>(
                    buf.as_raw(),
                    w,
                    h,
                    out_w,
                    out_h,
                    cos,
                    sin,
                    bilinear,
                    fill,
                );
                DynamicImage::ImageRgb8(RgbImage::from_raw(out_w, out_h, raw).unwrap())
            }
            _ => {
                let rgba_img = img.to_rgba8();
                let raw = rotate_buffer::<4, true>(
                    rgba_img.as_raw(),
                    w,
                    h,
                    out_w,
                    out_h,
                    cos,
                    sin,
                    bilinear,
                    fill_rgba,
                );
                DynamicImage::ImageRgba8(RgbaImage::from_raw(out_w, out_h, raw).unwrap())
            }
        }
    };

    let new_id = store.insert(rotated)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

fn op_transpose(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let method = match &req["method"] {
        Value::Number(n) => n.as_i64().ok_or("Invalid transpose method")?,
        Value::String(s) => match s.trim().to_ascii_uppercase().as_str() {
            "FLIP_LEFT_RIGHT" => 0,
            "FLIP_TOP_BOTTOM" => 1,
            "ROTATE_90" => 2,
            "ROTATE_180" => 3,
            "ROTATE_270" => 4,
            "TRANSPOSE" => 5,
            "TRANSVERSE" => 6,
            _ => return Err(format!("Unsupported transpose method: {s}")),
        },
        _ => return Err("Missing or invalid transpose method".into()),
    };
    let img = store.get(id)?;
    let out = match method {
        0 => img.fliph(),
        1 => img.flipv(),
        2 => img.rotate270(),
        3 => img.rotate180(),
        4 => img.rotate90(),
        5 => img.rotate90().fliph(),
        6 => img.rotate270().fliph(),
        _ => return Err(format!("Unsupported transpose method: {method}")),
    };
    let new_id = store.insert(out)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

enum PasteSource<'a> {
    Image(&'a DynamicImage),
    Color([u8; 4]),
}

fn paste_into(
    dst: &mut DynamicImage,
    src: PasteSource<'_>,
    mask: Option<&DynamicImage>,
    x0: i64,
    y0: i64,
    rw: u32,
    rh: u32,
) {
    let (dw, dh) = dst.dimensions();
    let Some((start_sx, start_sy, start_dx, start_dy, copy_w, copy_h)) =
        clip_region(dw, dh, rw, rh, x0, y0)
    else {
        return;
    };

    for dy in 0..copy_h {
        let sy = start_sy + dy;
        let ty = start_dy + dy;
        for dx in 0..copy_w {
            let sx = start_sx + dx;
            let tx = start_dx + dx;
            let spx = match src {
                PasteSource::Image(im) => get_rgba_pixel(im, sx, sy),
                PasteSource::Color(c) => c,
            };
            if let Some(m_img) = mask {
                let m = mask_alpha(m_img, sx, sy);
                if m == 0 {
                    continue;
                }
                match dst {
                    DynamicImage::ImageLuma8(p) => {
                        let sl = rgb_to_luma(spx[0], spx[1], spx[2]);
                        let dpx = p.get_pixel_mut(tx, ty);
                        dpx[0] = blend_channel(sl, dpx[0], m);
                    }
                    DynamicImage::ImageLumaA8(p) => {
                        let sl = rgb_to_luma(spx[0], spx[1], spx[2]);
                        let dpx = p.get_pixel_mut(tx, ty);
                        dpx.0 = blend_porter_duff_la(dpx.0, sl, m);
                    }
                    DynamicImage::ImageRgb8(p) => {
                        let dpx = p.get_pixel_mut(tx, ty);
                        dpx[0] = blend_channel(spx[0], dpx[0], m);
                        dpx[1] = blend_channel(spx[1], dpx[1], m);
                        dpx[2] = blend_channel(spx[2], dpx[2], m);
                    }
                    DynamicImage::ImageRgba8(p) => {
                        let dpx = p.get_pixel_mut(tx, ty);
                        dpx.0 = blend_porter_duff_over(dpx.0, [spx[0], spx[1], spx[2], m]);
                    }
                    _ => {}
                }
            } else {
                put_rgba_pixel(dst, tx, ty, spx);
            }
        }
    }
}

fn op_paste(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    let dst_id = req_id(req, "id")?;
    let src_id = opt_id(req, "src_id")?;
    let mask_id = opt_id(req, "mask_id")?;

    let (dst_w, dst_h, dst_mode) = {
        let dst = store.get(dst_id)?;
        (dst.width(), dst.height(), mode_str(dst))
    };

    let src_dims = match src_id {
        Some(sid) => Some(store.get(sid)?.dimensions()),
        None => None,
    };
    let color = if src_id.is_none() {
        Some(parse_opt_color(req.get("color"), dst_mode)?.ok_or("paste requires src_id or color")?)
    } else {
        None
    };

    let mask_dims = match mask_id {
        Some(mid) => {
            let m = store.get(mid)?;
            validate_mask(m)?;
            Some(m.dimensions())
        }
        None => None,
    };

    let (x0, y0, rw, rh) = match req.get("box") {
        None | Some(Value::Null) => {
            if let Some((sw, sh)) = src_dims {
                (0, 0, sw, sh)
            } else if let Some((mw, mh)) = mask_dims {
                (0, 0, mw, mh)
            } else {
                (0, 0, dst_w, dst_h)
            }
        }
        Some(v) => {
            let arr = v
                .as_array()
                .ok_or("Expected box array [x, y] or [x0, y0, x1, y1]")?;
            match arr.len() {
                2 => {
                    let x = parse_i64(&arr[0])?;
                    let y = parse_i64(&arr[1])?;
                    if let Some((sw, sh)) = src_dims {
                        (x, y, sw, sh)
                    } else if let Some((mw, mh)) = mask_dims {
                        (x, y, mw, mh)
                    } else {
                        return Err(
                            "Cannot determine paste region size from 2-element box without src_id or mask_id"
                                .into(),
                        );
                    }
                }
                4 => {
                    let bx0 = parse_i64(&arr[0])?;
                    let by0 = parse_i64(&arr[1])?;
                    let bx1 = parse_i64(&arr[2])?;
                    let by1 = parse_i64(&arr[3])?;
                    if bx1 < bx0 || by1 < by0 {
                        return Err("Invalid paste box: x1 < x0 or y1 < y0".into());
                    }
                    let w = bx1
                        .checked_sub(bx0)
                        .and_then(|d| u32::try_from(d).ok())
                        .ok_or("Paste box width overflow")?;
                    let h = by1
                        .checked_sub(by0)
                        .and_then(|d| u32::try_from(d).ok())
                        .ok_or("Paste box height overflow")?;
                    (bx0, by0, w, h)
                }
                _ => return Err("Paste box must have 2 or 4 elements".into()),
            }
        }
    };

    if let Some((sw, sh)) = src_dims
        && (sw != rw || sh != rh)
    {
        return Err("Paste box size does not match source image size".into());
    }
    if let Some((mw, mh)) = mask_dims
        && (mw != rw || mh != rh)
    {
        return Err("Mask size does not match paste region size".into());
    }

    if rw > 0 && rh > 0 {
        let self_src = if src_id == Some(dst_id) {
            Some(store.get(dst_id)?.clone())
        } else {
            None
        };
        let self_mask = if mask_id == Some(dst_id) {
            Some(store.get(dst_id)?.clone())
        } else {
            None
        };

        // Temporarily remove dst (all validation has already succeeded, so no error can occur).
        let mut dst = store.images.remove(&dst_id).unwrap();
        let src_ref = match (src_id, self_src.as_ref(), color) {
            (_, Some(cloned), _) => PasteSource::Image(cloned),
            (Some(sid), None, _) => PasteSource::Image(store.images.get(&sid).unwrap()),
            (None, None, Some(c)) => PasteSource::Color(c),
            (None, None, None) => unreachable!(),
        };
        let mask_ref = match (mask_id, self_mask.as_ref()) {
            (_, Some(cloned)) => Some(cloned),
            (Some(mid), None) => Some(store.images.get(&mid).unwrap()),
            (None, None) => None,
        };
        paste_into(&mut dst, src_ref, mask_ref, x0, y0, rw, rh);
        store.images.insert(dst_id, dst);
    }

    Ok(image_info(dst_id, store.get(dst_id)?))
}

fn op_composite(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let im1_id = req_id(req, "im1_id")?;
    let im2_id = req_id(req, "im2_id")?;
    let mask_id = req_id(req, "mask_id")?;

    let im1 = store.get(im1_id)?;
    let im2 = store.get(im2_id)?;
    let mask = store.get(mask_id)?;

    validate_mask(mask)?;
    let (w, h) = im1.dimensions();
    if im2.dimensions() != (w, h) || mask.dimensions() != (w, h) {
        return Err("Images and mask must have identical dimensions".into());
    }

    let out_mode = match (mode_str(im1), mode_str(im2)) {
        ("L", "L") => "L",
        ("LA", "LA") | ("L", "LA") | ("LA", "L") => "LA",
        ("RGB", "RGB") | ("RGB", "L") | ("L", "RGB") => "RGB",
        _ => "RGBA",
    };

    let out = match out_mode {
        "L" => {
            let mut buf = GrayImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let m = mask_alpha(mask, x, y);
                    let p1 = get_rgba_pixel(im1, x, y);
                    let p2 = get_rgba_pixel(im2, x, y);
                    let l1 = rgb_to_luma(p1[0], p1[1], p1[2]);
                    let l2 = rgb_to_luma(p2[0], p2[1], p2[2]);
                    buf.put_pixel(x, y, Luma([blend_channel(l1, l2, m)]));
                }
            }
            DynamicImage::ImageLuma8(buf)
        }
        "LA" => {
            let mut buf = GrayAlphaImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let m = mask_alpha(mask, x, y);
                    let p1 = get_rgba_pixel(im1, x, y);
                    let p2 = get_rgba_pixel(im2, x, y);
                    let l1 = rgb_to_luma(p1[0], p1[1], p1[2]);
                    let l2 = rgb_to_luma(p2[0], p2[1], p2[2]);
                    buf.put_pixel(
                        x,
                        y,
                        LumaA([blend_channel(l1, l2, m), blend_channel(p1[3], p2[3], m)]),
                    );
                }
            }
            DynamicImage::ImageLumaA8(buf)
        }
        "RGB" => {
            let mut buf = RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let m = mask_alpha(mask, x, y);
                    let p1 = get_rgba_pixel(im1, x, y);
                    let p2 = get_rgba_pixel(im2, x, y);
                    buf.put_pixel(
                        x,
                        y,
                        Rgb([
                            blend_channel(p1[0], p2[0], m),
                            blend_channel(p1[1], p2[1], m),
                            blend_channel(p1[2], p2[2], m),
                        ]),
                    );
                }
            }
            DynamicImage::ImageRgb8(buf)
        }
        _ => {
            let mut buf = RgbaImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let m = mask_alpha(mask, x, y);
                    let p1 = get_rgba_pixel(im1, x, y);
                    let p2 = get_rgba_pixel(im2, x, y);
                    buf.put_pixel(
                        x,
                        y,
                        Rgba([
                            blend_channel(p1[0], p2[0], m),
                            blend_channel(p1[1], p2[1], m),
                            blend_channel(p1[2], p2[2], m),
                            blend_channel(p1[3], p2[3], m),
                        ]),
                    );
                }
            }
            DynamicImage::ImageRgba8(buf)
        }
    };

    let new_id = store.insert(out)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

fn op_alpha_composite(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let im1_id = req_id(req, "im1_id")?;
    let im2_id = req_id(req, "im2_id")?;
    let (dest_x, dest_y) = match req.get("dest") {
        None | Some(Value::Null) => (0, 0),
        Some(v) => parse_xy_i64(v)?,
    };

    let im1 = store.get(im1_id)?;
    let im2 = store.get(im2_id)?;
    let (w1, h1) = im1.dimensions();
    let (w2, h2) = im2.dimensions();

    let mut out = im1.to_rgba8();
    if let Some((start_sx, start_sy, start_dx, start_dy, copy_w, copy_h)) =
        clip_region(w1, h1, w2, h2, dest_x, dest_y)
    {
        for dy in 0..copy_h {
            let sy = start_sy + dy;
            let ty = start_dy + dy;
            for dx in 0..copy_w {
                let sx = start_sx + dx;
                let tx = start_dx + dx;
                let src_px = get_rgba_pixel(im2, sx, sy);
                let dst_px = out.get_pixel_mut(tx, ty);
                dst_px.0 = blend_porter_duff_over(dst_px.0, src_px);
            }
        }
    }

    let new_id = store.insert(DynamicImage::ImageRgba8(out))?;
    Ok(image_info(new_id, store.get(new_id)?))
}

fn op_blur(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let radius = match req.get("radius") {
        None | Some(Value::Null) => 2.0,
        Some(v) => parse_f64(v)?,
    };
    let clamped = (radius as f32).clamp(0.0, MAX_BLUR_RADIUS);
    let img = store.get(id)?;
    let out = if clamped == 0.0 {
        img.clone()
    } else {
        img.blur(clamped)
    };
    let new_id = store.insert(out)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

fn op_fit(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let (target_w, target_h) = parse_size(&req["size"])?;
    let filter = parse_resample(req.get("resample"), FilterType::CatmullRom)?;
    let (cx, cy) = match req.get("centering") {
        None | Some(Value::Null) => (0.5, 0.5),
        Some(v) => {
            let arr = v.as_array().ok_or("Expected [cx, cy] centering array")?;
            if arr.len() != 2 {
                return Err("Centering must have 2 elements".into());
            }
            (
                parse_f64(&arr[0])?.clamp(0.0, 1.0),
                parse_f64(&arr[1])?.clamp(0.0, 1.0),
            )
        }
    };

    let img = store.get(id)?;
    let (src_w, src_h) = img.dimensions();
    let lhs = u64::from(src_w) * u64::from(target_h);
    let rhs = u64::from(target_w) * u64::from(src_h);

    let (crop_x, crop_y, crop_w, crop_h) = if lhs > rhs {
        let cw = ((f64::from(src_h) * f64::from(target_w) / f64::from(target_h)).round() as u32)
            .clamp(1, src_w);
        let ox = ((f64::from(src_w - cw)) * cx).round() as u32;
        (ox.min(src_w - cw), 0, cw, src_h)
    } else if lhs < rhs {
        let ch = ((f64::from(src_w) * f64::from(target_h) / f64::from(target_w)).round() as u32)
            .clamp(1, src_h);
        let oy = ((f64::from(src_h - ch)) * cy).round() as u32;
        (0, oy.min(src_h - ch), src_w, ch)
    } else {
        (0, 0, src_w, src_h)
    };

    let fitted = img
        .crop_imm(crop_x, crop_y, crop_w, crop_h)
        .resize_exact(target_w, target_h, filter);
    let new_id = store.insert(fitted)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

#[inline]
fn blend_pixel_cov(img: &mut DynamicImage, x: i64, y: i64, color: [u8; 4], cov: f32) {
    if cov <= 0.0 || x < 0 || y < 0 {
        return;
    }
    let (w, h) = img.dimensions();
    if x >= i64::from(w) || y >= i64::from(h) {
        return;
    }
    let eff_a = ((f32::from(color[3]) * cov.clamp(0.0, 1.0)).round() as u32).min(255) as u8;
    if eff_a == 0 {
        return;
    }
    let ux = x as u32;
    let uy = y as u32;
    match img {
        DynamicImage::ImageLuma8(p) => {
            let l = rgb_to_luma(color[0], color[1], color[2]);
            let dpx = p.get_pixel_mut(ux, uy);
            dpx[0] = blend_channel(l, dpx[0], eff_a);
        }
        DynamicImage::ImageLumaA8(p) => {
            let l = rgb_to_luma(color[0], color[1], color[2]);
            let dpx = p.get_pixel_mut(ux, uy);
            dpx.0 = blend_porter_duff_la(dpx.0, l, eff_a);
        }
        DynamicImage::ImageRgb8(p) => {
            let dpx = p.get_pixel_mut(ux, uy);
            dpx[0] = blend_channel(color[0], dpx[0], eff_a);
            dpx[1] = blend_channel(color[1], dpx[1], eff_a);
            dpx[2] = blend_channel(color[2], dpx[2], eff_a);
        }
        DynamicImage::ImageRgba8(p) => {
            let dpx = p.get_pixel_mut(ux, uy);
            dpx.0 = blend_porter_duff_over(dpx.0, [color[0], color[1], color[2], eff_a]);
        }
        _ => {}
    }
}

#[inline]
fn clamp_min_bound(v: f64, dim: u32) -> i64 {
    v.floor().clamp(0.0, f64::from(dim)) as i64
}

#[inline]
fn clamp_max_bound(v: f64, dim: u32) -> i64 {
    v.ceil().clamp(-1.0, f64::from(dim) - 1.0) as i64
}

fn draw_rectangle(
    img: &mut DynamicImage,
    bx: (f64, f64, f64, f64),
    fill: Option<[u8; 4]>,
    outline: Option<[u8; 4]>,
    width: u32,
) {
    let (w, h) = img.dimensions();
    let ix0 = bx.0.floor().clamp(-1e9, 1e9) as i64;
    let iy0 = bx.1.floor().clamp(-1e9, 1e9) as i64;
    let ix1 = bx.2.floor().clamp(-1e9, 1e9) as i64;
    let iy1 = bx.3.floor().clamp(-1e9, 1e9) as i64;

    let min_x = ix0.max(0);
    let max_x = ix1.min(i64::from(w) - 1);
    let min_y = iy0.max(0);
    let max_y = iy1.min(i64::from(h) - 1);
    if min_x > max_x || min_y > max_y {
        return;
    }

    if let Some(c) = fill {
        for py in min_y..=max_y {
            for px in min_x..=max_x {
                blend_pixel_cov(img, px, py, c, 1.0);
            }
        }
    }

    if let Some(c) = outline
        && width > 0
    {
        let lw = i64::from(width);
        let top_end = iy0.saturating_add(lw - 1).min(iy1);
        let bot_start = iy1.saturating_sub(lw - 1).max(top_end.saturating_add(1));
        let left_end = ix0.saturating_add(lw - 1).min(ix1);
        let right_start = ix1.saturating_sub(lw - 1).max(left_end.saturating_add(1));

        // Top band
        for py in iy0.max(0)..=top_end.min(i64::from(h) - 1) {
            for px in min_x..=max_x {
                blend_pixel_cov(img, px, py, c, 1.0);
            }
        }
        // Bottom band
        for py in bot_start.max(0)..=iy1.min(i64::from(h) - 1) {
            for px in min_x..=max_x {
                blend_pixel_cov(img, px, py, c, 1.0);
            }
        }
        // Left & right middle bands (without re-drawing corners)
        let mid_y0 = top_end.saturating_add(1).max(0);
        let mid_y1 = bot_start.saturating_sub(1).min(i64::from(h) - 1);
        if mid_y0 <= mid_y1 {
            let lx0 = ix0.max(0);
            let lx1 = left_end.min(i64::from(w) - 1);
            let rx0 = right_start.max(0);
            let rx1 = ix1.min(i64::from(w) - 1);
            for py in mid_y0..=mid_y1 {
                for px in lx0..=lx1 {
                    blend_pixel_cov(img, px, py, c, 1.0);
                }
                for px in rx0..=rx1 {
                    blend_pixel_cov(img, px, py, c, 1.0);
                }
            }
        }
    }
}

fn draw_ellipse(
    img: &mut DynamicImage,
    bx: (f64, f64, f64, f64),
    fill: Option<[u8; 4]>,
    outline: Option<[u8; 4]>,
    width: u32,
) {
    let (w, h) = img.dimensions();
    let cx = 0.5 * (bx.0 + bx.2 + 1.0);
    let cy = 0.5 * (bx.1 + bx.3 + 1.0);
    let rx = (0.5 * (bx.2 - bx.0 + 1.0)).max(0.5);
    let ry = (0.5 * (bx.3 - bx.1 + 1.0)).max(0.5);
    let lw = f64::from(width);
    let rx_in = (rx - lw).max(0.0);
    let ry_in = (ry - lw).max(0.0);
    let has_hole = rx_in > 0.0 && ry_in > 0.0;

    let min_x = clamp_min_bound(cx - rx - 1.0, w);
    let max_x = clamp_max_bound(cx + rx + 1.0, w);
    let min_y = clamp_min_bound(cy - ry - 1.0, h);
    let max_y = clamp_max_bound(cy + ry + 1.0, h);
    if min_x > max_x || min_y > max_y {
        return;
    }

    let inv_rx2 = 1.0 / (rx * rx);
    let inv_ry2 = 1.0 / (ry * ry);
    let inv_rx_in2 = if has_hole { 1.0 / (rx_in * rx_in) } else { 0.0 };
    let inv_ry_in2 = if has_hole { 1.0 / (ry_in * ry_in) } else { 0.0 };
    let draw_outline = outline.is_some() && width > 0;

    const OFFSETS: [f64; 4] = [0.125, 0.375, 0.625, 0.875];

    for py in min_y..=max_y {
        let dy_c = (py as f64 + 0.5) - cy;
        let min_dy = (dy_c.abs() - 0.5).max(0.0);
        let max_dy = dy_c.abs() + 0.5;
        let min_dy2_out = min_dy * min_dy * inv_ry2;
        if min_dy2_out > 1.0 {
            continue;
        }
        let max_dy2_out = max_dy * max_dy * inv_ry2;
        let min_dy2_in = min_dy * min_dy * inv_ry_in2;
        let max_dy2_in = max_dy * max_dy * inv_ry_in2;

        for px in min_x..=max_x {
            let dx_c = (px as f64 + 0.5) - cx;
            let min_dx = (dx_c.abs() - 0.5).max(0.0);
            let max_dx = dx_c.abs() + 0.5;

            // Fast reject completely outside outer ellipse.
            if min_dx * min_dx * inv_rx2 + min_dy2_out > 1.0 {
                continue;
            }

            let all_in_outer = max_dx * max_dx * inv_rx2 + max_dy2_out <= 1.0;

            let (fill_cov, out_cov) = if all_in_outer {
                if !draw_outline {
                    (1.0_f32, 0.0_f32)
                } else if !has_hole || min_dx * min_dx * inv_rx_in2 + min_dy2_in > 1.0 {
                    // Completely outside inner hole -> 100% outline.
                    (1.0_f32, 1.0_f32)
                } else if max_dx * max_dx * inv_rx_in2 + max_dy2_in <= 1.0 {
                    // Completely inside inner hole -> 0% outline.
                    (1.0_f32, 0.0_f32)
                } else {
                    let mut out_hits = 0u32;
                    for oy in OFFSETS {
                        let sy = (py as f64 + oy) - cy;
                        let sy2_in = sy * sy * inv_ry_in2;
                        for ox in OFFSETS {
                            let sx = (px as f64 + ox) - cx;
                            if sx * sx * inv_rx_in2 + sy2_in > 1.0 {
                                out_hits += 1;
                            }
                        }
                    }
                    (1.0_f32, out_hits as f32 / 16.0)
                }
            } else {
                let mut fill_hits = 0u32;
                let mut out_hits = 0u32;
                for oy in OFFSETS {
                    let sy = (py as f64 + oy) - cy;
                    let sy2_out = sy * sy * inv_ry2;
                    let sy2_in = sy * sy * inv_ry_in2;
                    for ox in OFFSETS {
                        let sx = (px as f64 + ox) - cx;
                        if sx * sx * inv_rx2 + sy2_out <= 1.0 {
                            fill_hits += 1;
                            if draw_outline && (!has_hole || sx * sx * inv_rx_in2 + sy2_in > 1.0) {
                                out_hits += 1;
                            }
                        }
                    }
                }
                (fill_hits as f32 / 16.0, out_hits as f32 / 16.0)
            };

            if let Some(c) = fill
                && fill_cov > 0.0
            {
                blend_pixel_cov(img, px, py, c, fill_cov);
            }
            if let Some(c) = outline
                && draw_outline
                && out_cov > 0.0
            {
                blend_pixel_cov(img, px, py, c, out_cov);
            }
        }
    }
}

#[inline]
fn rounded_rect_sdf(x: f64, y: f64, cx: f64, cy: f64, hx: f64, hy: f64, r: f64) -> f64 {
    let qx = (x - cx).abs() - (hx - r);
    let qy = (y - cy).abs() - (hy - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn draw_rounded_rectangle(
    img: &mut DynamicImage,
    bx: (f64, f64, f64, f64),
    radius: f64,
    fill: Option<[u8; 4]>,
    outline: Option<[u8; 4]>,
    width: u32,
) {
    let (w, h) = img.dimensions();
    let bw = (bx.2 - bx.0 + 1.0).max(1.0);
    let bh = (bx.3 - bx.1 + 1.0).max(1.0);
    let cx = 0.5 * (bx.0 + bx.2 + 1.0);
    let cy = 0.5 * (bx.1 + bx.3 + 1.0);
    let hx = 0.5 * bw;
    let hy = 0.5 * bh;
    let r = radius.clamp(0.0, hx.min(hy));
    let lw = f64::from(width);
    let draw_outline = outline.is_some() && width > 0;

    let min_x = clamp_min_bound(bx.0 - 1.0, w);
    let max_x = clamp_max_bound(bx.2 + 1.0, w);
    let min_y = clamp_min_bound(bx.1 - 1.0, h);
    let max_y = clamp_max_bound(bx.3 + 1.0, h);
    if min_x > max_x || min_y > max_y {
        return;
    }

    for py in min_y..=max_y {
        let y = py as f64 + 0.5;
        for px in min_x..=max_x {
            let x = px as f64 + 0.5;
            let sdf = rounded_rect_sdf(x, y, cx, cy, hx, hy, r);
            if sdf >= 0.5 {
                continue;
            }
            let outer_cov = (0.5 - sdf).clamp(0.0, 1.0) as f32;
            if let Some(c) = fill
                && outer_cov > 0.0
            {
                blend_pixel_cov(img, px, py, c, outer_cov);
            }
            if let Some(c) = outline
                && draw_outline
            {
                let inner_cov = (0.5 - (sdf + lw)).clamp(0.0, 1.0) as f32;
                let out_cov = (outer_cov - inner_cov).clamp(0.0, 1.0);
                if out_cov > 0.0 {
                    blend_pixel_cov(img, px, py, c, out_cov);
                }
            }
        }
    }
}

#[inline]
fn point_to_segment_dist(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-12 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len2).clamp(0.0, 1.0);
    let proj_x = ax + t * dx;
    let proj_y = ay + t * dy;
    (px - proj_x).hypot(py - proj_y)
}

fn draw_segment(
    img: &mut DynamicImage,
    p0: (f64, f64),
    p1: (f64, f64),
    color: [u8; 4],
    width: u32,
) {
    if width == 0 {
        return;
    }
    let (w, h) = img.dimensions();
    let ax = p0.0 + 0.5;
    let ay = p0.1 + 0.5;
    let bx = p1.0 + 0.5;
    let by = p1.1 + 0.5;

    let half_w = 0.5 * f64::from(width);
    let margin = half_w + 1.0;

    let min_y = clamp_min_bound(ay.min(by) - margin, h);
    let max_y = clamp_max_bound(ay.max(by) + margin, h);
    if min_y > max_y {
        return;
    }

    let dx = bx - ax;
    let dy = by - ay;
    let len = dx.hypot(dy);
    let abs_dy = dy.abs();
    let seg_min_x = ax.min(bx) - margin;
    let seg_max_x = ax.max(bx) + margin;

    for py in min_y..=max_y {
        let y = py as f64 + 0.5;
        let (x_lo, x_hi) = if abs_dy < 1e-9 {
            (seg_min_x, seg_max_x)
        } else {
            let x_on_line = ax + dx * (y - ay) / dy;
            let horiz_hw = margin * len / abs_dy;
            (
                (x_on_line - horiz_hw).max(seg_min_x),
                (x_on_line + horiz_hw).min(seg_max_x),
            )
        };
        let min_x = clamp_min_bound(x_lo, w);
        let max_x = clamp_max_bound(x_hi, w);
        for px in min_x..=max_x {
            let d = point_to_segment_dist(px as f64 + 0.5, y, ax, ay, bx, by);
            let cov = (half_w + 0.5 - d).clamp(0.0, 1.0) as f32;
            if cov > 0.0 {
                blend_pixel_cov(img, px, py, color, cov);
            }
        }
    }
}

fn fill_polygon(img: &mut DynamicImage, points: &[(f64, f64)], color: [u8; 4]) {
    let (w, h) = img.dimensions();
    let shifted: Vec<(f64, f64)> = points.iter().map(|&(x, y)| (x + 0.5, y + 0.5)).collect();

    let mut min_xf = f64::INFINITY;
    let mut max_xf = f64::NEG_INFINITY;
    let mut min_yf = f64::INFINITY;
    let mut max_yf = f64::NEG_INFINITY;
    for &(x, y) in &shifted {
        min_xf = min_xf.min(x);
        max_xf = max_xf.max(x);
        min_yf = min_yf.min(y);
        max_yf = max_yf.max(y);
    }

    let x_start = clamp_min_bound(min_xf, w);
    let x_end = clamp_max_bound(max_xf, w);
    let y_start = clamp_min_bound(min_yf, h);
    let y_end = clamp_max_bound(max_yf, h);
    if x_start > x_end || y_start > y_end {
        return;
    }

    let span_w = (x_end - x_start + 1) as usize;
    let mut row_cov = vec![0u8; span_w];
    let mut xs = Vec::with_capacity(shifted.len());
    let n = shifted.len();
    let clip_left = x_start as f64;
    let clip_right = (x_end + 1) as f64;

    for py in y_start..=y_end {
        row_cov.fill(0);
        for sub_y in 0..4 {
            let sy = py as f64 + (f64::from(sub_y) + 0.5) * 0.25;
            xs.clear();
            for i in 0..n {
                let (x0, y0) = shifted[i];
                let (x1, y1) = shifted[(i + 1) % n];
                if (y0 <= sy && y1 > sy) || (y1 <= sy && y0 > sy) {
                    let t = (sy - y0) / (y1 - y0);
                    xs.push(x0 + t * (x1 - x0));
                }
            }
            xs.sort_by(f64::total_cmp);
            for pair in xs.chunks_exact(2) {
                let xl = pair[0].max(clip_left);
                let xr = pair[1].min(clip_right);
                if xr <= xl {
                    continue;
                }
                let px_l = xl.floor() as i64;
                let px_r = xr.floor() as i64;
                if px_l == px_r {
                    if px_l >= x_start && px_l <= x_end {
                        let c = ((xr - xl) * 4.0).round() as u8;
                        let idx = (px_l - x_start) as usize;
                        row_cov[idx] = row_cov[idx].saturating_add(c).min(16);
                    }
                } else {
                    if px_l >= x_start && px_l <= x_end {
                        let c = (((px_l + 1) as f64 - xl) * 4.0).round() as u8;
                        let idx = (px_l - x_start) as usize;
                        row_cov[idx] = row_cov[idx].saturating_add(c).min(16);
                    }
                    let mid_start = (px_l + 1).max(x_start);
                    let mid_end = (px_r - 1).min(x_end);
                    for px in mid_start..=mid_end {
                        let idx = (px - x_start) as usize;
                        row_cov[idx] = row_cov[idx].saturating_add(4).min(16);
                    }
                    if px_r >= x_start && px_r <= x_end && xr > px_r as f64 {
                        let c = ((xr - px_r as f64) * 4.0).round() as u8;
                        let idx = (px_r - x_start) as usize;
                        row_cov[idx] = row_cov[idx].saturating_add(c).min(16);
                    }
                }
            }
        }
        for (i, &cov_num) in row_cov.iter().enumerate() {
            if cov_num > 0 {
                blend_pixel_cov(
                    img,
                    x_start + i as i64,
                    py,
                    color,
                    f32::from(cov_num) / 16.0,
                );
            }
        }
    }
}

fn op_draw(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let op = req["draw_op"]
        .as_str()
        .or_else(|| req["op"].as_str())
        .ok_or("Missing draw op")?;
    let mode = mode_str(store.get(id)?);

    let width = match req.get("width") {
        None | Some(Value::Null) => 1u32,
        Some(v) => {
            let w = v.as_i64().ok_or("Invalid line width")?;
            if w < 0 || w > i64::from(MAX_LINE_WIDTH) {
                return Err(format!(
                    "Line width {w} out of allowed range 0..={MAX_LINE_WIDTH}"
                ));
            }
            w as u32
        }
    };

    let fill = parse_opt_color(req.get("fill"), mode)?;
    let outline = parse_opt_color(req.get("outline"), mode)?;

    match op {
        "rectangle" => {
            let bx = parse_box_f64(&req["xy"])?;
            let img = store.get_mut(id)?;
            draw_rectangle(img, bx, fill, outline, width);
        }
        "ellipse" => {
            let bx = parse_box_f64(&req["xy"])?;
            let img = store.get_mut(id)?;
            draw_ellipse(img, bx, fill, outline, width);
        }
        "rounded_rectangle" => {
            let bx = parse_box_f64(&req["xy"])?;
            let radius = match req.get("radius") {
                None | Some(Value::Null) => 0.0,
                Some(v) => parse_f64(v)?,
            };
            if radius < 0.0 {
                return Err("Rounded rectangle radius must be non-negative".into());
            }
            let img = store.get_mut(id)?;
            draw_rounded_rectangle(img, bx, radius, fill, outline, width);
        }
        "line" => {
            let pts = parse_points(&req["xy"], MAX_POLYGON_VERTICES)?;
            let color = fill.or(outline);
            if let Some(c) = color
                && width > 0
            {
                let img = store.get_mut(id)?;
                if pts.len() == 1 {
                    draw_segment(img, pts[0], pts[0], c, width);
                } else {
                    for pair in pts.windows(2) {
                        draw_segment(img, pair[0], pair[1], c, width);
                    }
                }
            }
        }
        "polygon" => {
            let pts = parse_points(&req["xy"], MAX_POLYGON_VERTICES)?;
            if pts.len() < 3 {
                return Err("Polygon requires at least 3 vertices".into());
            }
            let img = store.get_mut(id)?;
            if let Some(c) = fill {
                fill_polygon(img, &pts, c);
            }
            if let Some(c) = outline
                && width > 0
            {
                for i in 0..pts.len() {
                    draw_segment(img, pts[i], pts[(i + 1) % pts.len()], c, width);
                }
            }
        }
        "point" => {
            let pts = parse_points(&req["xy"], MAX_DRAW_POINTS)?;
            let color = fill.or(outline);
            if let Some(c) = color {
                let img = store.get_mut(id)?;
                for (x, y) in pts {
                    blend_pixel_cov(img, x.floor() as i64, y.floor() as i64, c, 1.0);
                }
            }
        }
        _ => return Err(format!("Unsupported draw op: {op}")),
    }

    Ok(image_info(id, store.get(id)?))
}

fn op_getpixel(store: &ImageStore, req: &Value) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let (x, y) = parse_xy_i64(&req["xy"])?;
    let img = store.get(id)?;
    let (w, h) = img.dimensions();
    if x < 0 || y < 0 || x >= i64::from(w) || y >= i64::from(h) {
        return Err("Pixel coordinates out of bounds".into());
    }
    let ux = x as u32;
    let uy = y as u32;
    Ok(match img {
        DynamicImage::ImageLuma8(p) => json!(p.get_pixel(ux, uy)[0]),
        DynamicImage::ImageLumaA8(p) => {
            let px = p.get_pixel(ux, uy);
            json!([px[0], px[1]])
        }
        DynamicImage::ImageRgb8(p) => {
            let px = p.get_pixel(ux, uy);
            json!([px[0], px[1], px[2]])
        }
        DynamicImage::ImageRgba8(p) => {
            let px = p.get_pixel(ux, uy);
            json!([px[0], px[1], px[2], px[3]])
        }
        _ => {
            let px = img.get_pixel(ux, uy);
            json!([px[0], px[1], px[2], px[3]])
        }
    })
}

fn op_putpixel(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let (x, y) = parse_xy_i64(&req["xy"])?;
    let (w, h, mode) = {
        let img = store.get(id)?;
        (img.width(), img.height(), mode_str(img))
    };
    if x < 0 || y < 0 || x >= i64::from(w) || y >= i64::from(h) {
        return Err("Pixel coordinates out of bounds".into());
    }
    let val = req
        .get("value")
        .filter(|v| !v.is_null())
        .or_else(|| req.get("color").filter(|v| !v.is_null()))
        .ok_or("Missing pixel value")?;
    let rgba = parse_color(val, mode)?;
    put_rgba_pixel(store.get_mut(id)?, x as u32, y as u32, rgba);
    Ok(json!({"ok": true}))
}

fn op_copy(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    store.ensure_capacity()?;
    let id = req_id(req, "id")?;
    let cloned = store.get(id)?.clone();
    let new_id = store.insert(cloned)?;
    Ok(image_info(new_id, store.get(new_id)?))
}

struct LimitedWriter {
    buf: Vec<u8>,
    limit: usize,
}

impl LimitedWriter {
    fn new(limit: usize) -> Self {
        Self {
            buf: Vec::new(),
            limit,
        }
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len().saturating_add(data.len()) > self.limit {
            return Err(io::Error::other("Encoded image exceeds 16 MiB limit"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn op_save(
    store: &ImageStore,
    files: &mut BTreeMap<String, (PathBuf, String)>,
    temp_dir: &mut Option<tempfile::TempDir>,
    req: &Value,
) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let img = store.get(id)?;

    let req_token = req
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let save_token = req["save_token"].as_bool().unwrap_or(false);

    if let Some(tok) = req_token {
        validate_token(tok)?;
    }

    let fmt_raw = req
        .get("format")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_uppercase)
        .or_else(|| {
            req_token.and_then(|t| t.rsplit_once('.').map(|(_, ext)| ext.to_ascii_uppercase()))
        })
        .unwrap_or_else(|| "PNG".to_string());

    let (img_fmt, fmt_name, ext) = match fmt_raw.as_str() {
        "PNG" => (ImageFormat::Png, "PNG", "png"),
        "JPEG" | "JPG" => (ImageFormat::Jpeg, "JPEG", "jpg"),
        "WEBP" => (ImageFormat::WebP, "WEBP", "webp"),
        _ => return Err(format!("Unsupported save format: {fmt_raw}")),
    };

    let quality = match req.get("quality") {
        None | Some(Value::Null) => 85u8,
        Some(v) => {
            let q = v.as_i64().ok_or("Invalid quality value")?;
            q.clamp(1, 100) as u8
        }
    };

    let mut writer = LimitedWriter::new(MAX_IO_BYTES);
    match img_fmt {
        ImageFormat::Png => img
            .write_with_encoder(PngEncoder::new(&mut writer))
            .map_err(|e| e.to_string())?,
        ImageFormat::Jpeg => img
            .write_with_encoder(JpegEncoder::new_with_quality(&mut writer, quality))
            .map_err(|e| e.to_string())?,
        ImageFormat::WebP => img
            .write_with_encoder(WebPEncoder::new_lossless(&mut writer))
            .map_err(|e| e.to_string())?,
        _ => unreachable!(),
    }
    let bytes = writer.buf;

    if req_token.is_some() || save_token {
        let dir = ensure_temp_dir(temp_dir)?.to_path_buf();
        let token = if let Some(tok) = req_token {
            tok.to_owned()
        } else {
            let mut idx = files.len();
            while files.contains_key(&format!("@tmp_{idx}")) {
                idx += 1;
            }
            format!("@tmp_{idx}")
        };

        let mut tmp = tempfile::Builder::new()
            .prefix("img_")
            .suffix(&format!(".{ext}"))
            .tempfile_in(&dir)
            .map_err(|e| e.to_string())?;
        tmp.write_all(&bytes).map_err(|e| e.to_string())?;
        tmp.flush().map_err(|e| e.to_string())?;

        let (_file, path) = tmp.keep().map_err(|e| e.error.to_string())?;

        let filename = files
            .get(&token)
            .map(|(_, existing)| existing.clone())
            .unwrap_or_else(|| {
                let stem = token.trim_start_matches('@');
                if stem.contains('.') {
                    stem.to_owned()
                } else {
                    format!("{stem}.{ext}")
                }
            });

        if let Some((old, _)) = files.insert(token.clone(), (path, filename.clone()))
            && old.parent() == Some(dir.as_path())
            && !files.values().any(|(p, _)| p == &old)
        {
            let _ = fs::remove_file(old);
        }

        Ok(json!({
            "token": token,
            "name": filename,
            "format": fmt_name,
            "size": bytes.len(),
        }))
    } else {
        Ok(json!({
            "bytes_b64": B64.encode(&bytes),
            "format": fmt_name,
        }))
    }
}

fn op_close(store: &mut ImageStore, req: &Value) -> Result<Value, String> {
    let id = req_id(req, "id")?;
    let closed = store.images.remove(&id).is_some();
    Ok(json!({"ok": true, "closed": closed}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(
        store: &mut ImageStore,
        files: &mut BTreeMap<String, (PathBuf, String)>,
        temp_dir: &mut Option<tempfile::TempDir>,
        req: Value,
    ) -> Result<Value, String> {
        dispatch(store, files, temp_dir, &req)
    }

    #[test]
    fn test_new_colors_and_pixels() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        let rgb = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGB", "size": [10, 8], "color": "#112233"}),
        )
        .unwrap();
        assert_eq!(rgb["width"], 10);
        assert_eq!(rgb["height"], 8);
        assert_eq!(rgb["mode"], "RGB");
        let rgb_id = rgb["id"].as_u64().unwrap();
        let px = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "getpixel", "id": rgb_id, "xy": [5, 4]}),
        )
        .unwrap();
        assert_eq!(px, json!([0x11, 0x22, 0x33]));

        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "putpixel", "id": rgb_id, "xy": [5, 4], "value": "red"}),
        )
        .unwrap();
        let px = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "getpixel", "id": rgb_id, "xy": [5, 4]}),
        )
        .unwrap();
        assert_eq!(px, json!([255, 0, 0]));

        let rgba = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [4, 4], "color": "transparent"}),
        )
        .unwrap();
        let rgba_id = rgba["id"].as_u64().unwrap();
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": rgba_id, "xy": [0, 0]}),
            )
            .unwrap(),
            json!([0, 0, 0, 0])
        );

        let gray = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "L", "size": [4, 4], "color": 128}),
        )
        .unwrap();
        let gray_id = gray["id"].as_u64().unwrap();
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": gray_id, "xy": [1, 1]}),
            )
            .unwrap(),
            json!(128)
        );
    }

    #[test]
    fn test_draw_ellipse_and_shapes() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        let mask = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "L", "size": [64, 64], "color": 0}),
        )
        .unwrap();
        let mask_id = mask["id"].as_u64().unwrap();

        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({
                "action": "draw",
                "id": mask_id,
                "op": "ellipse",
                "xy": [4, 4, 59, 59],
                "fill": 255,
            }),
        )
        .unwrap();

        // Center should be filled, corners outside ellipse should stay 0.
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": mask_id, "xy": [32, 32]}),
            )
            .unwrap(),
            json!(255)
        );
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": mask_id, "xy": [0, 0]}),
            )
            .unwrap(),
            json!(0)
        );

        // Alpha-blended rounded_rectangle + polygon + line on RGBA.
        let canvas = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [64, 64], "color": [0, 0, 255, 255]}),
        )
        .unwrap();
        let cid = canvas["id"].as_u64().unwrap();
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({
                "action": "draw",
                "id": cid,
                "op": "rounded_rectangle",
                "xy": [10, 10, 50, 50],
                "radius": 8,
                "fill": [255, 0, 0, 128],
                "outline": "white",
                "width": 2,
            }),
        )
        .unwrap();
        let center = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "getpixel", "id": cid, "xy": [30, 30]}),
        )
        .unwrap();
        assert_eq!(center[0].as_u64().unwrap(), 128);
        assert_eq!(center[2].as_u64().unwrap(), 127);
        assert_eq!(center[3].as_u64().unwrap(), 255);

        // Draw limits: width > 64 and polygon > 256 vertices rejected.
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({
                    "action": "draw",
                    "id": cid,
                    "op": "line",
                    "xy": [0, 0, 10, 10],
                    "fill": "white",
                    "width": 65,
                }),
            )
            .is_err()
        );
        let too_many: Vec<[i32; 2]> = (0..257).map(|i| [i % 64, (i * 3) % 64]).collect();
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({
                    "action": "draw",
                    "id": cid,
                    "op": "polygon",
                    "xy": too_many,
                    "fill": "white",
                }),
            )
            .is_err()
        );
    }

    #[test]
    fn test_composite_and_alpha_composite() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        let im1 = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGB", "size": [10, 10], "color": [200, 0, 0]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let im2 = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGB", "size": [10, 10], "color": [0, 0, 100]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let mask = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "L", "size": [10, 10], "color": 0}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "putpixel", "id": mask, "xy": [0, 0], "value": 255}),
        )
        .unwrap();
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "putpixel", "id": mask, "xy": [1, 0], "value": 128}),
        )
        .unwrap();

        let comp = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "composite", "im1_id": im1, "im2_id": im2, "mask_id": mask}),
        )
        .unwrap();
        let cid = comp["id"].as_u64().unwrap();

        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": cid, "xy": [0, 0]}),
            )
            .unwrap(),
            json!([200, 0, 0])
        );
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": cid, "xy": [2, 0]}),
            )
            .unwrap(),
            json!([0, 0, 100])
        );
        let mid = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "getpixel", "id": cid, "xy": [1, 0]}),
        )
        .unwrap();
        assert_eq!(mid, json!([100, 0, 50]));

        // alpha_composite with dest offset.
        let bg = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [10, 10], "color": [0, 0, 255, 255]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let fg = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [4, 4], "color": [255, 0, 0, 128]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let ac = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "alpha_composite", "im1_id": bg, "im2_id": fg, "dest": [2, 2]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": ac, "xy": [0, 0]}),
            )
            .unwrap(),
            json!([0, 0, 255, 255])
        );
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": ac, "xy": [3, 3]}),
            )
            .unwrap(),
            json!([128, 0, 127, 255])
        );
    }

    #[test]
    fn test_paste_with_mask_and_negative_clip() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        let dst = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [20, 20], "color": [0, 0, 0, 0]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let src = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGB", "size": [10, 10], "color": [255, 0, 0]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let mask = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "L", "size": [10, 10], "color": 0}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "draw", "id": mask, "op": "rectangle", "xy": [5, 5, 9, 9], "fill": 255}),
        )
        .unwrap();

        // Paste at (-3, -3): source (5..10, 5..10) lands on dst (2..7, 2..7).
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "paste", "id": dst, "src_id": src, "box": [-3, -3], "mask_id": mask}),
        )
        .unwrap();

        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": dst, "xy": [0, 0]}),
            )
            .unwrap(),
            json!([0, 0, 0, 0])
        );
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": dst, "xy": [3, 3]}),
            )
            .unwrap(),
            json!([255, 0, 0, 255])
        );

        // Paste using RGBA alpha channel as mask.
        let sticker = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [4, 4], "color": [0, 255, 0, 128]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "paste", "id": dst, "src_id": sticker, "box": [10, 10], "mask_id": sticker}),
        )
        .unwrap();
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": dst, "xy": [11, 11]}),
            )
            .unwrap(),
            json!([0, 255, 0, 128])
        );
    }

    #[test]
    fn test_resize_crop_rotate_transpose_thumbnail_fit_blur() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        let id = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGB", "size": [40, 20], "color": "blue"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "draw", "id": id, "op": "rectangle", "xy": [10, 5, 29, 14], "fill": "red"}),
        )
        .unwrap();

        let resized = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "resize", "id": id, "size": [20, 10], "resample": 0}),
        )
        .unwrap();
        assert_eq!(resized["width"], 20);
        assert_eq!(resized["height"], 10);

        let cropped = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "crop", "id": id, "box": [10, 5, 30, 15]}),
        )
        .unwrap();
        assert_eq!(cropped["width"], 20);
        assert_eq!(cropped["height"], 10);
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": cropped["id"], "xy": [0, 0]}),
            )
            .unwrap(),
            json!([255, 0, 0])
        );

        let rot90 = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "rotate", "id": id, "angle": 90.0, "expand": true}),
        )
        .unwrap();
        assert_eq!(rot90["width"], 20);
        assert_eq!(rot90["height"], 40);

        let rot45 = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "rotate", "id": id, "angle": 45.0, "expand": true}),
        )
        .unwrap();
        assert!(rot45["width"].as_u64().unwrap() > 40);
        assert!(rot45["height"].as_u64().unwrap() > 20);

        let trans = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "transpose", "id": id, "method": 2}),
        )
        .unwrap();
        assert_eq!(trans["width"], 20);
        assert_eq!(trans["height"], 40);

        let fitted = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "fit", "id": id, "size": [16, 16]}),
        )
        .unwrap();
        assert_eq!(fitted["width"], 16);
        assert_eq!(fitted["height"], 16);

        let blurred = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "blur", "id": id, "radius": 100.0}),
        )
        .unwrap();
        assert_eq!(blurred["width"], 40);
        assert_eq!(blurred["height"], 20);

        let thumb = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "thumbnail", "id": id, "size": [20, 20]}),
        )
        .unwrap();
        assert_eq!(thumb["id"], id);
        assert_eq!(thumb["width"], 20);
        assert_eq!(thumb["height"], 10);
    }

    #[test]
    fn test_save_and_open_png_jpeg_webp() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        let id = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [16, 12], "color": [40, 120, 200, 255]}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        for (fmt, expected_fmt) in [
            ("PNG", "PNG"),
            ("JPEG", "JPEG"),
            ("JPG", "JPEG"),
            ("WEBP", "WEBP"),
        ] {
            let saved = call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "save", "id": id, "format": fmt, "quality": 90}),
            )
            .unwrap();
            assert_eq!(saved["format"], expected_fmt);
            let b64 = saved["bytes_b64"].as_str().unwrap();
            assert!(!b64.is_empty());

            let opened = call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "open", "bytes_b64": b64}),
            )
            .unwrap();
            assert_eq!(opened["width"], 16);
            assert_eq!(opened["height"], 12);
            assert_eq!(opened["format"], expected_fmt);
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "close", "id": opened["id"]}),
            )
            .unwrap();
        }

        // Save via save_token and open back via token.
        let tok_saved = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "save", "id": id, "format": "PNG", "save_token": true}),
        )
        .unwrap();
        let token = tok_saved["token"].as_str().unwrap().to_owned();
        assert!(files.contains_key(&token));
        let opened = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "open", "token": token}),
        )
        .unwrap();
        assert_eq!(opened["width"], 16);
        assert_eq!(opened["height"], 12);
        assert_eq!(opened["format"], "PNG");
    }

    #[test]
    fn test_limits_dimensions_and_max_open_images() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        // Exceeds 4096x4096 limit.
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "new", "mode": "L", "size": [4097, 1]}),
            )
            .is_err()
        );
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "new", "mode": "L", "size": [1, 4097]}),
            )
            .is_err()
        );
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "new", "mode": "L", "size": [0, 10]}),
            )
            .is_err()
        );

        // Max 16 open images simultaneously.
        let mut ids = Vec::new();
        for _ in 0..MAX_OPEN_IMAGES {
            let res = call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "new", "mode": "L", "size": [2, 2]}),
            )
            .unwrap();
            ids.push(res["id"].as_u64().unwrap());
        }
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "new", "mode": "L", "size": [2, 2]}),
            )
            .is_err()
        );

        // Closing one handle frees a slot.
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "close", "id": ids[0]}),
        )
        .unwrap();
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": ids[0], "xy": [0, 0]}),
            )
            .is_err()
        );
        let extra = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "L", "size": [2, 2]}),
        );
        assert!(extra.is_ok());

        // Resize beyond 4096 rejected.
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "resize", "id": ids[1], "size": [5000, 10]}),
            )
            .is_err()
        );

        // Input payload > 16 MiB rejected before decoding.
        let huge_b64 = "A".repeat(MAX_B64_LEN + 4);
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "open", "bytes_b64": huge_b64}),
            )
            .is_err()
        );

        // Invalid path-traversal token rejected on save.
        assert!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "save", "id": ids[1], "format": "PNG", "token": "../escape.png"}),
            )
            .is_err()
        );
    }

    #[test]
    fn test_draw_polygon_line_point_and_extreme_coords() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        let id = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGBA", "size": [32, 32], "color": "black"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();

        // Filled triangle polygon.
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({
                "action": "draw",
                "id": id,
                "op": "polygon",
                "xy": [[16, 4], [28, 28], [4, 28]],
                "fill": "red",
                "outline": "white",
                "width": 1,
            }),
        )
        .unwrap();
        let inside = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "getpixel", "id": id, "xy": [16, 20]}),
        )
        .unwrap();
        assert_eq!(inside, json!([255, 0, 0, 255]));
        let outside = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "getpixel", "id": id, "xy": [1, 1]}),
        )
        .unwrap();
        assert_eq!(outside, json!([0, 0, 0, 255]));

        // Horizontal line + single point.
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "draw", "id": id, "op": "line", "xy": [2, 2, 10, 2], "fill": "blue", "width": 1}),
        )
        .unwrap();
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": id, "xy": [6, 2]}),
            )
            .unwrap(),
            json!([0, 0, 255, 255])
        );
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "draw", "id": id, "op": "point", "xy": [30, 30], "fill": "white"}),
        )
        .unwrap();
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": id, "xy": [30, 30]}),
            )
            .unwrap(),
            json!([255, 255, 255, 255])
        );

        // Extreme coordinates must clip safely without integer overflow or panic.
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "draw", "id": id, "op": "rectangle", "xy": [-1e20, -1e20, -1e19, -1e19], "fill": "white", "outline": "red", "width": 3}),
        )
        .unwrap();
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "draw", "id": id, "op": "ellipse", "xy": [1e20, 1e20, 2e20, 2e20], "fill": "white"}),
        )
        .unwrap();
    }

    #[test]
    fn test_rotate_ccw_orientation_convert_copy_and_paste_color() {
        let mut store = ImageStore::default();
        let mut files = BTreeMap::new();
        let mut temp = None;

        // 4x2 image with red pixel at top-right (3, 0).
        let id = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "new", "mode": "RGB", "size": [4, 2], "color": "black"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "putpixel", "id": id, "xy": [3, 0], "value": "red"}),
        )
        .unwrap();

        // 90 deg CCW moves top-right (3, 0) to top-left (0, 0) in 2x4 result.
        let r90 = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "rotate", "id": id, "angle": 90.0, "expand": true}),
        )
        .unwrap();
        assert_eq!(r90["width"], 2);
        assert_eq!(r90["height"], 4);
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": r90["id"], "xy": [0, 0]}),
            )
            .unwrap(),
            json!([255, 0, 0])
        );

        // Convert to RGBA, copy, and paste solid color into a 4-tuple box.
        let rgba_id = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "convert", "id": id, "mode": "RGBA"}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        let copy_id = call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "copy", "id": rgba_id}),
        )
        .unwrap()["id"]
            .as_u64()
            .unwrap();
        assert_ne!(rgba_id, copy_id);

        call(
            &mut store,
            &mut files,
            &mut temp,
            json!({"action": "paste", "id": copy_id, "color": "#00ff0080", "box": [0, 0, 2, 2]}),
        )
        .unwrap();
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": copy_id, "xy": [1, 1]}),
            )
            .unwrap(),
            json!([0, 255, 0, 128])
        );
        // Original handle remains unchanged.
        assert_eq!(
            call(
                &mut store,
                &mut files,
                &mut temp,
                json!({"action": "getpixel", "id": rgba_id, "xy": [1, 1]}),
            )
            .unwrap(),
            json!([0, 0, 0, 255])
        );
    }
}
