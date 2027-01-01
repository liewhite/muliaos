//! 把图片处理成各服务商都收的样子：认得的格式、边长有限、不太大。长图切成几段，而不是缩到看不清。

use std::io::Cursor;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, GenericImageView, ImageFormat, ImageReader, Limits};

const PNG: &str = "image/png";
const JPEG: &str = "image/jpeg";
const GIF: &str = "image/gif";
const WEBP: &str = "image/webp";

pub const MIMES: [&str; 4] = [PNG, JPEG, GIF, WEBP];

/// 一次请求里图片多的时候，Anthropic 不收边长超过它的。
const LONGEST: u32 = 2000;
/// 短边不超过它的长图才切段，每段这么长；再大的模型自己也会缩小。
const SEGMENT: u32 = 1568;
/// 一张最多切几段，再长就先缩小。
const SEGMENTS: u32 = 12;
/// 编码后最多多大；服务商的上限是 5 MB，按 base64 之后算。
const LARGEST: usize = 3 << 20;

/// 开头几个字节是不是认得的图片。
pub fn sniff(head: &[u8]) -> Option<&'static str> {
    let format = image::guess_format(head).ok()?.to_mime_type();
    MIMES.into_iter().find(|known| *known == format)
}

/// 各段的类型和 base64，从上到下（或从左到右）。
pub fn prepare(source: &[u8]) -> Result<Vec<(&'static str, String)>, String> {
    let mime = sniff(source).ok_or("not a picture this program reads")?;
    let mut reader = ImageReader::new(Cursor::new(source)).with_guessed_format().map_err(|e| e.to_string())?;
    // 很小的文件也能解出巨大的图
    let mut limits = Limits::default();
    limits.max_alloc = Some(512 << 20);
    reader.limits(limits);
    let picture = reader.decode().map_err(|e| e.to_string())?;
    let (width, height) = picture.dimensions();
    if width.max(height) <= LONGEST && source.len() <= LARGEST {
        return Ok(vec![(mime, STANDARD.encode(source))]);
    }
    segments(picture).iter().map(encode).collect()
}

fn segments(picture: DynamicImage) -> Vec<DynamicImage> {
    let shrink = |p: DynamicImage, w, h| p.resize(w, h, image::imageops::FilterType::Lanczos3);
    let (width, height) = picture.dimensions();
    let (long, short) = (width.max(height), width.min(height));
    if long < short * 2 {
        return vec![if long > LONGEST { shrink(picture, LONGEST, LONGEST) } else { picture }];
    }
    // 短边缩到看得清的大小，长边随之，再切
    let scale = (f64::from(SEGMENT) / f64::from(short)).min(f64::from(SEGMENT * SEGMENTS) / f64::from(long)).min(1.0);
    let size = |n: u32| ((f64::from(n) * scale) as u32).max(1);
    let picture = if scale < 1.0 { shrink(picture, size(width), size(height)) } else { picture };
    let (width, height) = picture.dimensions();
    let cuts = (0..width.max(height)).step_by(SEGMENT as usize);
    cuts.map(|at| match height >= width {
        true => picture.crop_imm(0, at, width, SEGMENT.min(height - at)),
        false => picture.crop_imm(at, 0, SEGMENT.min(width - at), height),
    })
    .collect()
}

/// 截图用 PNG 又小又清楚；太大的（照片）换成 JPEG。
fn encode(picture: &DynamicImage) -> Result<(&'static str, String), String> {
    let mut out = Cursor::new(Vec::new());
    picture.write_to(&mut out, ImageFormat::Png).map_err(|e| e.to_string())?;
    if out.get_ref().len() <= LARGEST {
        return Ok((PNG, STANDARD.encode(out.get_ref())));
    }
    let mut out = Vec::new();
    picture.to_rgb8().write_with_encoder(JpegEncoder::new_with_quality(&mut out, 85)).map_err(|e| e.to_string())?;
    Ok((JPEG, STANDARD.encode(out)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(width, height).write_to(&mut out, ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn sizes(source: &[u8]) -> Vec<(u32, u32)> {
        let all = prepare(source).unwrap();
        all.iter().map(|(_, b)| image::load_from_memory(&STANDARD.decode(b).unwrap()).unwrap().dimensions()).collect()
    }

    #[test]
    fn long_pictures_are_cut_and_large_ones_shrunk() {
        let small = png(800, 1500);
        assert_eq!(prepare(&small).unwrap(), [(PNG, STANDARD.encode(&small))], "nothing to change");
        assert_eq!(sizes(&png(1000, 4000)), [(1000, 1568), (1000, 1568), (1000, 864)]);
        assert_eq!(sizes(&png(4000, 1000)), [(1568, 1000), (1568, 1000), (864, 1000)]);
        assert_eq!(sizes(&png(4000, 3000)), [(2000, 1500)]);
        assert_eq!(sizes(&png(100, 40000)).len(), 12);
        assert!(prepare(b"%PDF").is_err());
    }
}
