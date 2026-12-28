//! 从专辑封面提取可视化配色。
//!
//! 取色结果尽量偏向「鲜亮、中等亮度」，避免封面上大片黑边 / 白底把配色拉灰；
//! 封面本身就是灰白图片时返回 `None`，由调用方回退到内置 `Palette`。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 封面提取出的三段色标（结构与内置 `Palette::colors()` 一致）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CoverPalette {
    pub colors: [[f32; 3]; 3],
}

impl CoverPalette {
    /// 从图片字节提取配色；图片无法解码或近乎灰白时返回 `None`。
    pub fn from_image(bytes: &[u8]) -> Option<Self> {
        let image = image::load_from_memory(bytes).ok()?;
        let small = image.thumbnail(48, 48).to_rgba8();
        let pixels: Vec<[u8; 4]> = small.pixels().map(|pixel| pixel.0).collect();
        Self::from_pixels(&pixels)
    }

    pub(crate) fn from_pixels(pixels: &[[u8; 4]]) -> Option<Self> {
        let mut buckets: HashMap<u32, Bucket> = HashMap::new();
        for &[r, g, b, a] in pixels {
            if a < 128 {
                continue;
            }
            // 每个通道保留高 4 位做桶，减少相近颜色的抖动。
            let key = (u32::from(r >> 4) << 8) | (u32::from(g >> 4) << 4) | u32::from(b >> 4);
            let bucket = buckets.entry(key).or_default();
            bucket.r += f32::from(r);
            bucket.g += f32::from(g);
            bucket.b += f32::from(b);
            bucket.count += 1.0;
        }

        let mut ranked: Vec<(f32, [f32; 3])> = buckets
            .into_values()
            .filter_map(|bucket| {
                if bucket.count < 1.0 {
                    return None;
                }
                let color = [
                    bucket.r / bucket.count / 255.0,
                    bucket.g / bucket.count / 255.0,
                    bucket.b / bucket.count / 255.0,
                ];
                let (_, saturation, value) = rgb_to_hsv(color);
                let weight = bucket.count * (0.2 + saturation) * brightness_weight(value);
                Some((weight, color))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut chosen: Vec<[f32; 3]> = Vec::new();
        for (_, color) in ranked {
            let (_, saturation, _) = rgb_to_hsv(color);
            if saturation < 0.12 {
                continue;
            }
            if chosen
                .iter()
                .any(|existing| rgb_distance(*existing, color) < 0.22)
            {
                continue;
            }
            chosen.push(normalize(color));
            if chosen.len() == 3 {
                break;
            }
        }

        let primary = chosen.first().copied()?;
        while chosen.len() < 3 {
            let (hue, saturation, value) = rgb_to_hsv(primary);
            let derived = if chosen.len() == 1 {
                hsv_to_rgb(
                    (hue + 0.11) % 1.0,
                    (saturation * 0.9).clamp(0.45, 0.9),
                    (value * 0.96).clamp(0.55, 0.9),
                )
            } else {
                hsv_to_rgb(
                    (hue + 1.0 - 0.13) % 1.0,
                    (saturation * 0.9).clamp(0.45, 0.9),
                    (value * 1.04).clamp(0.55, 0.9),
                )
            };
            if chosen
                .iter()
                .any(|existing| rgb_distance(*existing, derived) < 0.08)
            {
                chosen.push(hsv_to_rgb((hue + 0.5) % 1.0, 0.65, 0.78));
            } else {
                chosen.push(derived);
            }
        }

        Some(Self {
            colors: [chosen[0], chosen[1], chosen[2]],
        })
    }

    /// 在色标上取色，`t` 为 0~1。
    pub fn color_at(&self, t: f32) -> [f32; 3] {
        sample_colors(&self.colors, t)
    }

    /// 界面强调色：取色标中点，与封面光晕保持一致。
    pub fn accent(&self) -> [f32; 3] {
        self.color_at(0.5)
    }
}

#[derive(Default)]
struct Bucket {
    r: f32,
    g: f32,
    b: f32,
    count: f32,
}

/// 在任意三色色标上线性插值。
pub fn sample_colors(colors: &[[f32; 3]; 3], t: f32) -> [f32; 3] {
    let t = t.clamp(0.0, 1.0) * (colors.len() - 1) as f32;
    let lo = t.floor() as usize;
    let hi = (lo + 1).min(colors.len() - 1);
    let k = t - lo as f32;
    let a = colors[lo];
    let b = colors[hi];
    [
        a[0] + (b[0] - a[0]) * k,
        a[1] + (b[1] - a[1]) * k,
        a[2] + (b[2] - a[2]) * k,
    ]
}

fn brightness_weight(value: f32) -> f32 {
    if value < 0.12 {
        0.15
    } else if value > 0.94 {
        0.25
    } else {
        1.0
    }
}

fn normalize(color: [f32; 3]) -> [f32; 3] {
    let (hue, saturation, value) = rgb_to_hsv(color);
    hsv_to_rgb(hue, saturation.clamp(0.42, 0.88), value.clamp(0.62, 0.9))
}

fn rgb_distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dr = a[0] - b[0];
    let dg = a[1] - b[1];
    let db = a[2] - b[2];
    (dr * dr + dg * dg + db * db).sqrt()
}

fn rgb_to_hsv(color: [f32; 3]) -> (f32, f32, f32) {
    let [r, g, b] = color;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let hue = if delta <= f32::EPSILON {
        0.0
    } else if max == r {
        ((g - b) / delta).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };
    let saturation = if max <= f32::EPSILON {
        0.0
    } else {
        delta / max
    };
    (hue, saturation, max)
}

fn hsv_to_rgb(hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    let hue = hue.rem_euclid(1.0) * 6.0;
    let chroma = value * saturation;
    let x = chroma * (1.0 - (hue % 2.0 - 1.0).abs());
    let (r, g, b) = match hue as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    let m = value - chroma;
    [r + m, g + m, b + m]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_a_vivid_palette_from_a_red_cover() {
        let mut pixels = vec![[220u8, 30, 40, 255]; 20];
        pixels.extend(vec![[30u8, 60, 220, 255]; 4]);
        pixels.extend(vec![[250u8, 250, 250, 255]; 2]);

        let palette = CoverPalette::from_pixels(&pixels).expect("palette");
        assert_eq!(palette.colors.len(), 3);
        // 主色保留红色调。
        assert!(palette.colors[0][0] > palette.colors[0][2]);
        // 三段色互不相同，且在有效范围内。
        assert_ne!(palette.colors[0], palette.colors[1]);
        assert_ne!(palette.colors[1], palette.colors[2]);
        for color in palette.colors {
            for channel in color {
                assert!((0.0..=1.0).contains(&channel));
            }
        }
    }

    #[test]
    fn grayscale_covers_fall_back() {
        let pixels = vec![[128u8, 128, 128, 255]; 16];
        assert!(CoverPalette::from_pixels(&pixels).is_none());
    }

    #[test]
    fn color_at_interpolates_and_clamps() {
        let palette = CoverPalette {
            colors: [[0.0, 0.0, 0.0], [0.5, 0.5, 0.5], [1.0, 1.0, 1.0]],
        };
        assert_eq!(palette.color_at(-1.0), [0.0, 0.0, 0.0]);
        assert_eq!(palette.color_at(0.0), [0.0, 0.0, 0.0]);
        assert_eq!(palette.color_at(0.5), [0.5, 0.5, 0.5]);
        assert_eq!(palette.color_at(2.0), [1.0, 1.0, 1.0]);
    }
}
