//! carrot's `navigation/preview.py`: one small tmpfs PNG of the route map
//! shared by Carrot Web and the cluster HUD (never model input), with the
//! reason it shows what it shows.
use std::{io::Write, path::Path};

pub const PREVIEW_PATH: &str = "/dev/shm/carrot_nav_map.png";
pub const STATUS_PATH: &str = "/dev/shm/carrot_nav_status.json";
/// Carrot Web touches this while a page shows the map.
pub const WEB_DEMAND_PATH: &str = "/dev/shm/carrot_nav_web";
pub const STOCK_WEB_PATH: &str = "/dev/shm/carrot_stock_nav_web";
pub const PREVIEW_MAX_AGE: f64 = 2.;

/// `preview_fresh`: modified within 2 s by the wall clock.
pub fn fresh(path: &Path) -> bool {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| std::time::SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age.as_secs_f64() < PREVIEW_MAX_AGE)
}

/// Why the map shows what it shows, as `write` left it.
pub fn reason(path: &Path) -> Option<String> {
    let status: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    status["reason"].as_str().map(str::to_owned)
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend(crc.to_be_bytes());
}

/// An 8-bit grayscale PNG (fast compression, as PIL's `compress_level=1`).
pub fn encode_gray(image: &[u8], width: u32, height: u32) -> std::io::Result<Vec<u8>> {
    if image.len() != (width * height) as usize {
        return Err(std::io::Error::other("preview size"));
    }
    let mut raw = Vec::with_capacity(image.len() + height as usize);
    for row in image.chunks_exact(width as usize) {
        raw.push(0); // filter: none
        raw.extend_from_slice(row);
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&raw)?;
    let data = encoder.finish()?;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::with_capacity(13);
    header.extend(width.to_be_bytes());
    header.extend(height.to_be_bytes());
    header.extend([8, 0, 0, 0, 0]); // 8-bit, grayscale, deflate, no filter, no interlace
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &data);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, path)
}

/// Commit status, still image, optional camera layers and guidance together.
/// The trailer also works for static locations and stopped cars without FOL1.
pub fn write_stock_web(
    path: &Path,
    reason: &str,
    png: &[u8],
    guidance: Option<&crate::display::MapGuidance>,
) -> std::io::Result<()> {
    let mut bytes = Vec::with_capacity(reason.len() + 1 + png.len() + 192);
    bytes.extend_from_slice(reason.as_bytes());
    bytes.push(b'\n');
    bytes.extend_from_slice(png);
    if let Some(info) = guidance.filter(|_| !png.is_empty()) {
        let start = bytes.len();
        serde_json::to_writer(&mut bytes, info)?;
        bytes.extend_from_slice(&((bytes.len() - start) as u32).to_le_bytes());
        bytes.extend_from_slice(b"NAV1");
    }
    replace(path, &bytes)
}

pub fn stock_guidance(bytes: &[u8]) -> Option<(&[u8], crate::display::MapGuidance)> {
    let body = bytes.strip_suffix(b"NAV1")?;
    let (body, size) = body.split_at_checked(body.len().checked_sub(4)?)?;
    let length = u32::from_le_bytes(size.try_into().ok()?) as usize;
    let (png, meta) = body.split_at_checked(body.len().checked_sub(length)?)?;
    Some((png, serde_json::from_slice(meta).ok()?))
}

/// Split the optional follow layers without copying the background. The image
/// returned to ordinary map.png clients always ends at the original PNG.
pub fn follow_layers(bytes: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let body = bytes.strip_suffix(b"FOL1")?;
    let (body, lens) = body.split_at_checked(body.len().checked_sub(8)?)?;
    let first = u32::from_le_bytes(lens[..4].try_into().ok()?) as usize;
    let next = u32::from_le_bytes(lens[4..].try_into().ok()?) as usize;
    let (png, extra) = body.split_at_checked(first)?;
    let (background, metadata) = extra.split_at_checked(next)?;
    (!png.is_empty() && !background.is_empty() && !metadata.is_empty())
        .then_some((png, background, metadata))
}

/// `write_preview`: the image, then its reason, each replaced atomically.
pub fn write(
    image: &[u8],
    width: u32,
    height: u32,
    reason: &str,
    dir: &Path,
) -> std::io::Result<()> {
    let png = encode_gray(image, width, height)?;
    replace(&dir.join("carrot_nav_map.png"), &png)?;
    let status = serde_json::json!({"reason": reason}).to_string();
    replace(&dir.join("carrot_nav_status.json"), status.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_png_reference() {
        // CRC of "IEND" with no data, as every PNG ends.
        assert_eq!(crc32(b"IEND"), 0xae42_6082);
    }

    #[test]
    fn png_has_the_signature_header_and_round_trips_through_inflate() {
        let image: Vec<u8> = (0..16u8).collect();
        let png = encode_gray(&image, 4, 4).unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 4);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        let length = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let mut inflated = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::ZlibDecoder::new(&png[41..41 + length]),
            &mut inflated,
        )
        .unwrap();
        assert_eq!(inflated.len(), 4 * 5);
        assert_eq!(&inflated[1..5], &[0, 1, 2, 3]);
        assert!(encode_gray(&image, 5, 4).is_err());
    }

    #[test]
    fn write_replaces_the_image_and_the_reason() {
        let dir = std::env::temp_dir().join(format!("mapsd-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write(&[0; 4], 2, 2, "route", &dir).unwrap();
        let status = std::fs::read_to_string(dir.join("carrot_nav_status.json")).unwrap();
        assert_eq!(status, r#"{"reason":"route"}"#);
        assert_eq!(
            reason(&dir.join("carrot_nav_status.json")).as_deref(),
            Some("route")
        );
        assert!(fresh(&dir.join("carrot_nav_map.png")));
        let web = dir.join("stock_web");
        let guidance = crate::display::MapGuidance::new("last_fix", None, false);
        write_stock_web(&web, "ready", b"png", Some(&guidance)).unwrap();
        let data = std::fs::read(&web).unwrap();
        assert_eq!(stock_guidance(&data[6..]), Some((&b"png"[..], guidance)));
        assert!(stock_guidance(b"badNAV1").is_none());
        write_stock_web(&web, "ready", b"png", None).unwrap();
        assert_eq!(std::fs::read(&web).unwrap(), b"ready\npng");
        write_stock_web(&web, "route_recalculating", &[], None).unwrap();
        assert_eq!(std::fs::read(&web).unwrap(), b"route_recalculating\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("carrot_nav_status.json")).unwrap(),
            status
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
