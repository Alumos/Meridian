//! Pure-Rust Evan Wallace `ThumbHash` encoder (~20–25 bytes raw, ~28–36 chars Base64)
//! for instant zero-flash poster/backdrop placeholders on Web Cinema.

use std::f32::consts::PI;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::DynamicImage;
use image::imageops::FilterType;

/// Maximum pixel dimension accepted by `ThumbHash` before encoding.
pub const MAX_DIMENSION: u32 = 100;

/// Encodes a [`DynamicImage`] into a Base64-encoded `ThumbHash`, downscaling to fit
/// within `100×100` while preserving its aspect ratio.
#[must_use]
pub fn encode_dynamic_image(image: &DynamicImage) -> Option<String> {
    let orig_w = image.width();
    let orig_h = image.height();
    if orig_w == 0 || orig_h == 0 {
        return None;
    }

    let resized = if orig_w > MAX_DIMENSION || orig_h > MAX_DIMENSION {
        image.resize(MAX_DIMENSION, MAX_DIMENSION, FilterType::Triangle)
    } else {
        image.clone()
    };
    let rgba = resized.to_rgba8();
    let width = usize::try_from(rgba.width()).ok()?;
    let height = usize::try_from(rgba.height()).ok()?;
    let raw_hash = encode_rgba(width, height, rgba.as_raw())?;
    Some(STANDARD.encode(raw_hash))
}

/// Encodes an RGBA8 pixel buffer (`1 <= width <= 100`, `1 <= height <= 100`) into raw
/// `ThumbHash` bytes.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn encode_rgba(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > 100 || height > 100 {
        return None;
    }
    let pixel_count = width.checked_mul(height)?;
    if rgba.len() != pixel_count.checked_mul(4)? {
        return None;
    }

    let width_f = f32::from(u16::try_from(width).ok()?);
    let height_f = f32::from(u16::try_from(height).ok()?);
    let pixel_count_f = width_f * height_f;

    let mut avg_red = 0.0_f32;
    let mut avg_green = 0.0_f32;
    let mut avg_blue = 0.0_f32;
    let mut avg_alpha = 0.0_f32;

    for px in rgba.chunks_exact(4) {
        let alpha = f32::from(px[3]) / 255.0;
        avg_red += alpha / 255.0 * f32::from(px[0]);
        avg_green += alpha / 255.0 * f32::from(px[1]);
        avg_blue += alpha / 255.0 * f32::from(px[2]);
        avg_alpha += alpha;
    }
    if avg_alpha > 0.0 {
        avg_red /= avg_alpha;
        avg_green /= avg_alpha;
        avg_blue /= avg_alpha;
    }

    let has_alpha = avg_alpha < pixel_count_f;
    let luma_limit: u8 = if has_alpha { 5 } else { 7 };
    let max_dim = width_f.max(height_f);
    let luma_x = round_clamped_usize(
        f32::from(luma_limit) * width_f / max_dim,
        1,
        usize::from(luma_limit),
    );
    let luma_y = round_clamped_usize(
        f32::from(luma_limit) * height_f / max_dim,
        1,
        usize::from(luma_limit),
    );

    let mut luma = Vec::with_capacity(pixel_count);
    let mut chroma_p = Vec::with_capacity(pixel_count);
    let mut chroma_q = Vec::with_capacity(pixel_count);
    let mut alpha_ch = Vec::with_capacity(if has_alpha { pixel_count } else { 0 });

    for px in rgba.chunks_exact(4) {
        let alpha = f32::from(px[3]) / 255.0;
        let inv = 1.0 - alpha;
        let red = avg_red * inv + alpha / 255.0 * f32::from(px[0]);
        let green = avg_green * inv + alpha / 255.0 * f32::from(px[1]);
        let blue = avg_blue * inv + alpha / 255.0 * f32::from(px[2]);
        luma.push((red + green + blue) / 3.0);
        chroma_p.push((red + green) * 0.5 - blue);
        chroma_q.push(red - green);
        if has_alpha {
            alpha_ch.push(alpha);
        }
    }

    let luma_dct = encode_channel(&luma, width, height, luma_x.max(3), luma_y.max(3));
    let yellow_blue = encode_channel(&chroma_p, width, height, 3, 3);
    let red_green = encode_channel(&chroma_q, width, height, 3, 3);
    let alpha_dct = if has_alpha {
        encode_channel(&alpha_ch, width, height, 5, 5)
    } else {
        ChannelDct {
            dc: 1.0,
            ac: Vec::new(),
            scale: 1.0,
        }
    };

    let is_landscape = width > height;
    let header24 = u32::from(quantize_unit(luma_dct.dc, 63))
        | (u32::from(quantize_signed(yellow_blue.dc, 31.5, 63)) << 6)
        | (u32::from(quantize_signed(red_green.dc, 31.5, 63)) << 12)
        | (u32::from(quantize_unit(luma_dct.scale, 31)) << 18)
        | (u32::from(has_alpha) << 23);

    let short_axis = u16::try_from(if is_landscape { luma_y } else { luma_x }).ok()?;
    let header16 = (short_axis & 7)
        | (u16::from(quantize_unit(yellow_blue.scale, 63)) << 3)
        | (u16::from(quantize_unit(red_green.scale, 63)) << 9)
        | (u16::from(is_landscape) << 15);

    let mut hash = Vec::with_capacity(28);
    hash.extend_from_slice(&header24.to_le_bytes()[..3]);
    hash.extend_from_slice(&header16.to_le_bytes());

    if has_alpha {
        let alpha_byte =
            quantize_unit(alpha_dct.dc, 15) | (quantize_unit(alpha_dct.scale, 15) << 4);
        hash.push(alpha_byte);
    }

    let mut is_odd = false;
    for coeff in luma_dct
        .ac
        .iter()
        .chain(yellow_blue.ac.iter())
        .chain(red_green.ac.iter())
        .chain(alpha_dct.ac.iter())
    {
        let nibble = quantize_unit(*coeff, 15);
        if is_odd {
            if let Some(last) = hash.last_mut() {
                *last |= nibble << 4;
            }
        } else {
            hash.push(nibble);
        }
        is_odd = !is_odd;
    }

    Some(hash)
}

struct ChannelDct {
    dc: f32,
    ac: Vec<f32>,
    scale: f32,
}

fn encode_channel(
    channel: &[f32],
    width: usize,
    height: usize,
    nx: usize,
    ny: usize,
) -> ChannelDct {
    let width_f = f32::from(u16::try_from(width).unwrap_or(1));
    let height_f = f32::from(u16::try_from(height).unwrap_or(1));
    let inv_area = 1.0 / (width_f * height_f);

    let mut dc = 0.0_f32;
    let mut ac = Vec::new();
    let mut scale = 0.0_f32;
    let mut fx = vec![0.0_f32; width];

    for cy in 0..ny {
        let freq_y = f32::from(u8::try_from(cy).unwrap_or(0));
        let mut cx = 0_usize;
        while cx * ny < nx * (ny - cy) {
            let freq_x = f32::from(u8::try_from(cx).unwrap_or(0));
            for (col, slot) in fx.iter_mut().enumerate() {
                let col_f = f32::from(u16::try_from(col).unwrap_or(0));
                *slot = (PI / width_f * freq_x * (col_f + 0.5)).cos();
            }
            let mut sum = 0.0_f32;
            for row in 0..height {
                let row_f = f32::from(u16::try_from(row).unwrap_or(0));
                let fy = (PI / height_f * freq_y * (row_f + 0.5)).cos();
                let row_slice = &channel[row * width..(row + 1) * width];
                for (val, &cos_x) in row_slice.iter().zip(fx.iter()) {
                    sum += val * cos_x * fy;
                }
            }
            sum *= inv_area;
            if cx > 0 || cy > 0 {
                ac.push(sum);
                scale = scale.max(sum.abs());
            } else {
                dc = sum;
            }
            cx += 1;
        }
    }

    if scale > 0.0 {
        let half_inv_scale = 0.5 / scale;
        for val in &mut ac {
            *val = 0.5 + half_inv_scale * *val;
        }
    }

    ChannelDct { dc, ac, scale }
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn quantize_unit(value: f32, max_val: u8) -> u8 {
    let clamped = value.clamp(0.0, 1.0);
    (clamped * f32::from(max_val)).round() as u8
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn quantize_signed(value: f32, half_scale: f32, max_val: u8) -> u8 {
    let mapped = (half_scale + half_scale * value.clamp(-1.0, 1.0)).clamp(0.0, f32::from(max_val));
    mapped.round() as u8
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn round_clamped_usize(value: f32, min_val: usize, max_val: usize) -> usize {
    let rounded = value.max(0.0).round() as usize;
    rounded.clamp(min_val, max_val)
}

#[cfg(test)]
mod tests {
    use image::{Rgba, RgbaImage};

    use super::*;

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::similar_names,
        clippy::too_many_lines
    )]
    fn decode_to_rgba(hash: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
        if hash.len() < 5 {
            return None;
        }
        let header24 = u32::from(hash[0]) | (u32::from(hash[1]) << 8) | (u32::from(hash[2]) << 16);
        let header16 = u16::from(hash[3]) | (u16::from(hash[4]) << 8);

        let luma_dc = f32::from((header24 & 63) as u8) / 63.0;
        let p_dc = f32::from(((header24 >> 6) & 63) as u8) / 31.5 - 1.0;
        let q_dc = f32::from(((header24 >> 12) & 63) as u8) / 31.5 - 1.0;
        let luma_scale = f32::from(((header24 >> 18) & 31) as u8) / 31.0;
        let has_alpha = (header24 >> 23) != 0;

        let p_scale = f32::from(((header16 >> 3) & 63) as u8) / 63.0;
        let q_scale = f32::from(((header16 >> 9) & 63) as u8) / 63.0;
        let is_landscape = (header16 >> 15) != 0;
        let luma_max = if has_alpha { 5_usize } else { 7_usize };
        let short_axis = usize::from(header16 & 7).max(1);
        let lx_raw = if is_landscape { luma_max } else { short_axis };
        let ly_raw = if is_landscape { short_axis } else { luma_max };
        let lx = lx_raw.max(3);
        let ly = ly_raw.max(3);

        let (a_dc, a_scale, ac_start) = if has_alpha {
            let alpha_byte = *hash.get(5)?;
            (
                f32::from(alpha_byte & 15) / 15.0,
                f32::from(alpha_byte >> 4) / 15.0,
                6_usize,
            )
        } else {
            (1.0, 1.0, 5_usize)
        };

        let mut ac_index = 0_usize;
        let mut decode_channel = |nx: usize, ny: usize, scale: f32| -> Vec<f32> {
            let mut ac = Vec::new();
            for cy in 0..ny {
                let mut cx = usize::from(cy == 0);
                while cx * ny < nx * (ny - cy) {
                    let byte = hash.get(ac_start + (ac_index >> 1)).copied().unwrap_or(0);
                    let nibble = (byte >> ((ac_index & 1) * 4)) & 15;
                    ac.push((f32::from(nibble) / 7.5 - 1.0) * scale);
                    ac_index += 1;
                    cx += 1;
                }
            }
            ac
        };

        let luma_ac = decode_channel(lx, ly, luma_scale);
        let p_ac = decode_channel(3, 3, p_scale);
        let q_ac = decode_channel(3, 3, q_scale);
        let a_ac = if has_alpha {
            decode_channel(5, 5, a_scale)
        } else {
            Vec::new()
        };

        let ratio = f32::from(u8::try_from(lx_raw).ok()?) / f32::from(u8::try_from(ly_raw).ok()?);
        let out_w = if ratio > 1.0 {
            32_usize
        } else {
            (32.0 * ratio).round().max(1.0) as usize
        };
        let out_h = if ratio > 1.0 {
            (32.0 / ratio).round().max(1.0) as usize
        } else {
            32_usize
        };
        let out_wf = f32::from(u16::try_from(out_w).ok()?);
        let out_hf = f32::from(u16::try_from(out_h).ok()?);

        let mut rgba = vec![0_u8; out_w * out_h * 4];
        let mut fx = [0.0_f32; 7];
        let mut fy = [0.0_f32; 7];

        for row in 0..out_h {
            let row_f = f32::from(u16::try_from(row).ok()?);
            for (cy, slot) in fy.iter_mut().enumerate().take(ly.max(5)) {
                *slot = (PI / out_hf * (row_f + 0.5) * f32::from(u8::try_from(cy).ok()?)).cos();
            }
            for col in 0..out_w {
                let col_f = f32::from(u16::try_from(col).ok()?);
                for (cx, slot) in fx.iter_mut().enumerate().take(lx.max(5)) {
                    *slot = (PI / out_wf * (col_f + 0.5) * f32::from(u8::try_from(cx).ok()?)).cos();
                }

                let mut luma = luma_dc;
                let mut idx = 0_usize;
                for (cy, &cos_y) in fy.iter().enumerate().take(ly) {
                    let mut cx = usize::from(cy == 0);
                    while cx * ly < lx * (ly - cy) {
                        luma += luma_ac[idx] * fx[cx] * cos_y * 2.0;
                        idx += 1;
                        cx += 1;
                    }
                }

                let mut chroma_p = p_dc;
                let mut chroma_q = q_dc;
                idx = 0;
                for (cy, &cos_y) in fy.iter().enumerate().take(3) {
                    let mut cx = usize::from(cy == 0);
                    while cx * 3 < 3 * (3 - cy) {
                        let basis = fx[cx] * cos_y * 2.0;
                        chroma_p += p_ac[idx] * basis;
                        chroma_q += q_ac[idx] * basis;
                        idx += 1;
                        cx += 1;
                    }
                }

                let mut alpha = a_dc;
                if has_alpha {
                    idx = 0;
                    for (cy, &cos_y) in fy.iter().enumerate().take(5) {
                        let mut cx = usize::from(cy == 0);
                        while cx * 5 < 5 * (5 - cy) {
                            alpha += a_ac[idx] * fx[cx] * cos_y * 2.0;
                            idx += 1;
                            cx += 1;
                        }
                    }
                }

                let blue = luma - (2.0 / 3.0) * chroma_p;
                let red = (3.0 * luma - blue + chroma_q) * 0.5;
                let green = red - chroma_q;

                let offset = (row * out_w + col) * 4;
                rgba[offset] = (red.clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[offset + 1] = (green.clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[offset + 2] = (blue.clamp(0.0, 1.0) * 255.0).round() as u8;
                rgba[offset + 3] = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }

        Some((out_w, out_h, rgba))
    }

    #[test]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss
    )]
    fn encodes_poster_and_backdrop_compactly_and_preserves_colors() {
        // 2:3 portrait poster gradient (top warm coral -> bottom deep indigo).
        let mut poster = RgbaImage::new(200, 300);
        for (x, y, px) in poster.enumerate_pixels_mut() {
            let t = y as f32 / 299.0;
            let r = (230.0 * (1.0 - t) + 20.0 * t).round() as u8;
            let g = (90.0 * (1.0 - t) + 35.0 * t).round() as u8;
            let b = (60.0 * (1.0 - t) + 180.0 * t).round() as u8;
            let _ = x;
            *px = Rgba([r, g, b, 255]);
        }
        let b64 = encode_dynamic_image(&DynamicImage::ImageRgba8(poster)).unwrap();
        let raw = STANDARD.decode(&b64).unwrap();
        assert!((18..=28).contains(&raw.len()), "raw len = {}", raw.len());

        let (dw, dh, decoded) = decode_to_rgba(&raw).unwrap();
        assert!(dh > dw, "portrait aspect preserved: {dw}x{dh}");
        // Top row should be warmer (higher red than blue), bottom row cooler (higher blue than red).
        let top_mid = (dw / 2) * 4;
        let bot_mid = ((dh - 1) * dw + dw / 2) * 4;
        assert!(decoded[top_mid] > decoded[top_mid + 2]);
        assert!(decoded[bot_mid + 2] > decoded[bot_mid]);

        // 16:9 landscape backdrop with semi-transparent margin.
        let mut backdrop = RgbaImage::from_pixel(320, 180, Rgba([40, 180, 120, 255]));
        for x in 0..80 {
            for y in 0..180 {
                backdrop.put_pixel(x, y, Rgba([40, 180, 120, 128]));
            }
        }
        let b64_alpha = encode_dynamic_image(&DynamicImage::ImageRgba8(backdrop)).unwrap();
        let raw_alpha = STANDARD.decode(&b64_alpha).unwrap();
        assert!((18..=32).contains(&raw_alpha.len()));
        let (aw, ah, decoded_alpha) = decode_to_rgba(&raw_alpha).unwrap();
        assert!(aw > ah, "landscape aspect preserved: {aw}x{ah}");
        let left_alpha = decoded_alpha[3];
        let right_alpha = decoded_alpha[(aw - 1) * 4 + 3];
        assert!(left_alpha < right_alpha);
    }

    #[test]
    fn rejects_empty_or_oversized_rgba() {
        assert!(encode_rgba(0, 10, &[]).is_none());
        assert!(encode_rgba(101, 10, &vec![0; 101 * 10 * 4]).is_none());
        assert!(encode_rgba(4, 4, &[0; 12]).is_none());
    }
}
