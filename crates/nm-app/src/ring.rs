//! 环形频谱场景（参考 VisualSpectrum）。
//!
//! 与 DSP 分开：`SpectrumProcessor` 只负责把采样变成 72 段平滑电平，
//! 这里负责把它铺成环形条、补上余晖拖尾和鼓点粒子。
//!
//! 参数由 [`VisualizerConfig`] 控制：条数、自转、余晖、粒子灵敏度、配色等。

use std::f64::consts::TAU;

use crate::visualizer::{VisualizerConfig, HEIGHT_RANGE, INTENSITY_RANGE};

const MAX_PARTICLES: usize = 700;
/// 每帧最多尝试生成的持续粒子数。
const MAX_SPAWN_PER_TICK: usize = 24;
/// 一次鼓点爆发最多多少粒子。
const MAX_BURST: usize = 140;

/// 显示电平的跟随速度（指数平滑，帧率无关）。
/// 参考 VisualSpectrum：上升 τ≈45ms、下降 τ≈154ms。
const ATTACK_RATE: f64 = 22.0;
const RELEASE_RATE: f64 = 6.5;
/// 中心圆低频的平滑速度：高 BPM 下避免封面跟着每一下鼓点抖动。
const CENTER_ATTACK_RATE: f32 = 14.0;
const CENTER_RELEASE_RATE: f32 = 4.5;
/// 频谱处理器的攻击平滑（60fps 下 0.75/帧）折算成的连续时间速率。
/// 用它把两帧之间的低频增量还原成与帧率无关的 onset 幅度。
const BEAT_ATTACK_RATE: f64 = 80.0;

#[derive(Debug, Clone, Copy)]
pub struct Particle {
    pub angle: f32,
    pub radius: f32,
    pub speed: f32,
    pub life: f32,
    /// 设计寿命：到达后粒子已经淡出，可以从场景里移除。
    pub ttl: f32,
    pub size: f32,
    /// 在色标上的位置（0~1），绘制时用来归并颜色桶。
    pub color_t: f32,
}

impl Particle {
    /// 0 → 刚生成，1 → 完全消失。
    pub fn progress(&self) -> f32 {
        if self.ttl <= 0.0 {
            1.0
        } else {
            (self.life / self.ttl).clamp(0.0, 1.0)
        }
    }
}

/// 粒子裁剪用的可视区域（像素）：粒子中心飞出这块矩形才移除。
///
/// 画布现在铺满整个窗口，不再有圆形遮罩，所以粒子会一直漂到场外才消失。
#[derive(Debug, Clone, Copy, Default)]
pub struct ViewBounds {
    pub width: f32,
    pub height: f32,
    /// 环心在窗口中的位置。
    pub center: [f32; 2],
    /// 环的外径（像素）；粒子半径以它为 1.0。
    pub radius_outer: f32,
}

impl ViewBounds {
    fn ready(&self) -> bool {
        self.width > 0.0 && self.height > 0.0 && self.radius_outer > 0.0
    }
}

pub struct RingScene {
    /// 平滑后的 0~1 电平；长度跟随配置里的条数。
    pub shown: Vec<f64>,
    /// 拖尾用的滞后电平。
    pub trail: Vec<f64>,
    pub particles: Vec<Particle>,
    /// 自转角（弧度）。
    pub rotation: f32,
    /// 平滑后的低频能量（0~1），用于封面光晕等界面联动。
    pub bass: f32,
    /// 平滑后的中心圆低频（最外 4 根条）：高 BPM 时平滑跟着拍点起伏。
    center_bass: f32,
    /// 最近拍点间隔（秒），用于高 BPM 下的不应期与粒子量调整。
    beat_interval: f32,
    /// 持续粒子发射的帧率无关累积量。
    emit_carry: f32,
    /// 上一帧的秒数，后处理余晖按它计算衰减。
    pub last_dt: f32,
    /// 已检测到的鼓点次数（调试 / 测试）。
    pub beats: u64,
    /// 歌词换句触发的短暂脉冲（0~1），驱动亮度、粒子与自转。
    lyric_boost: f32,
    /// 当前画布信息；由播放页每帧写入，用于把粒子裁到屏幕边缘。
    view: ViewBounds,
    /// 重采样后的目标电平（复用缓冲，避免每帧分配）。
    target: Vec<f64>,
    bass_avg: f64,
    /// 低频电平的波动幅度（ EMA 标准差估计），用于自适应鼓点阈值。
    bass_dev: f64,
    prev_bass: f64,
    /// 是否已经用第一帧建立了当前歌曲的低频基线。
    beat_seeded: bool,
    since_beat: f32,
    rng: Rng,
}

impl RingScene {
    pub fn new() -> Self {
        Self {
            shown: vec![0.0; VisualizerConfig::default().bars as usize],
            trail: vec![0.0; VisualizerConfig::default().bars as usize],
            particles: Vec::new(),
            rotation: 0.0,
            bass: 0.0,
            center_bass: 0.0,
            beat_interval: 0.0,
            emit_carry: 0.0,
            last_dt: 1.0 / 60.0,
            beats: 0,
            lyric_boost: 0.0,
            view: ViewBounds::default(),
            target: Vec::new(),
            bass_avg: 0.0,
            bass_dev: 0.0,
            prev_bass: 0.0,
            beat_seeded: false,
            since_beat: 99.0,
            rng: Rng::new(0x9E37_79B9_7F4A_7C15),
        }
    }

    /// 切歌时清空，避免上一首的余晖拖到新曲目上。
    pub fn reset(&mut self) {
        self.shown.iter_mut().for_each(|value| *value = 0.0);
        self.trail.iter_mut().for_each(|value| *value = 0.0);
        self.target.clear();
        self.particles.clear();
        self.bass_avg = 0.0;
        self.bass_dev = 0.0;
        self.prev_bass = 0.0;
        self.beat_seeded = false;
        self.since_beat = 99.0;
        self.bass = 0.0;
        self.center_bass = 0.0;
        self.beat_interval = 0.0;
        self.emit_carry = 0.0;
        self.beats = 0;
        self.lyric_boost = 0.0;
    }

    /// 歌词换句时给场景一个短暂脉冲：喷出粒子，并提高亮度与自转。
    pub fn lyric_excite(&mut self, strength: f32, config: &VisualizerConfig) {
        let strength = strength.clamp(0.0, 1.0);
        if strength <= 0.0 {
            return;
        }
        self.lyric_boost = self.lyric_boost.max(strength);
        if !config.particles && !config.burst {
            return;
        }

        let total = ((10.0 + 64.0 * strength).round() as usize)
            .min(MAX_BURST)
            .min(MAX_PARTICLES.saturating_sub(self.particles.len()));
        let speed_scale = config.particle_speed.clamp(0.2, 4.0);
        let life_scale = config.particle_life.clamp(0.2, 4.0);
        for _ in 0..total {
            let ttl = self.rng.range_f32(0.7, 1.6) * life_scale;
            self.particles.push(Particle {
                angle: self.rng.range_f32(0.0, TAU as f32),
                radius: self.rng.range_f32(0.58, 0.96),
                speed: (0.22 + self.rng.range_f32(0.0, 0.34) + strength * 0.28) * speed_scale,
                life: 0.0,
                ttl,
                size: self.rng.range_f32(1.0, 2.8),
                color_t: self.rng.range_f32(0.0, 1.0),
            });
        }
    }

    /// 当前歌词脉冲强度（0~1）。
    pub fn lyric_boost(&self) -> f32 {
        self.lyric_boost
    }

    /// 推进一帧。`dt` 单位秒，`bands` 是 DSP 输出的 0~1 电平。
    pub fn update(&mut self, dt: f32, bands: &[f64], config: &VisualizerConfig) {
        let dt = dt.clamp(0.001, 0.05);
        self.last_dt = dt;
        let count = config.bars.clamp(4, 512) as usize;
        if self.shown.len() != count {
            self.shown = vec![0.0; count];
            self.trail = vec![0.0; count];
        }

        resample_into(bands, count, &mut self.target);
        let gain = config.intensity.clamp(INTENSITY_RANGE.0, INTENSITY_RANGE.1) as f64;

        // 60fps 下也保持稳定：用时间常数而不是固定步长。
        let attack = 1.0 - (-ATTACK_RATE * dt as f64).exp();
        let release = 1.0 - (-RELEASE_RATE * dt as f64).exp();
        for (target, slot) in self.target.iter().zip(self.shown.iter_mut()) {
            let goal = (target * gain).clamp(0.0, 1.0);
            let k = if goal > *slot { attack } else { release };
            *slot += (goal - *slot) * k;
        }

        // 中心圆 / 封面缩放：在已平滑的条高上再做一次快起慢落，
        // 避免高 BPM 连续鼓点让封面一帧一跳。
        let raw_center = self.center_bass_level();
        let center_follow = if raw_center > self.center_bass {
            1.0 - (-CENTER_ATTACK_RATE * dt).exp()
        } else {
            1.0 - (-CENTER_RELEASE_RATE * dt).exp()
        };
        self.center_bass += (raw_center - self.center_bass) * center_follow;

        // 余晖：`afterglow` 越大，拖尾越慢消失。
        let follow = 1.0 - (-(2.0 + 22.0 * (1.0 - config.afterglow as f64)) * dt as f64).exp();
        for (shown, trail) in self.shown.iter().zip(self.trail.iter_mut()) {
            *trail += (*shown - *trail) * follow;
        }

        // 歌词触发的脉冲：换句时短暂加成，随后衰减。
        self.lyric_boost *= (-2.4 * dt).exp();
        if self.lyric_boost < 0.001 {
            self.lyric_boost = 0.0;
        }

        // 自转：0.4 rad/s ≈ 16 秒一圈；歌词重音时稍微加快。
        if config.rotate {
            let speed = 0.4 * config.rotate_speed.clamp(0.1, 4.0) + self.lyric_boost * 0.9;
            self.rotation = (self.rotation + dt * speed) % TAU as f32;
        }

        // 低频能量：快起慢落，供封面光晕等界面元素跟随。
        let bass = self.bass_level();
        let bass_follow = if bass > self.bass as f64 {
            1.0 - (-18.0 * dt as f64).exp()
        } else {
            1.0 - (-3.5 * dt as f64).exp()
        };
        self.bass = (self.bass as f64 + (bass - self.bass as f64) * bass_follow) as f32;

        self.update_particles(dt);
        if config.particles {
            self.emit(dt, config);
        }
        if config.burst {
            // 鼓点检测用未经过环形条额外释放平滑的原始低频，拍点更及时。
            let beat_bass = self.beat_bass_level();
            self.detect_beat(dt, config, beat_bass);
        }
    }

    /// 低频（前 8%）的平均电平，和 VisualSpectrum 的鼓点检测范围一致。
    fn bass_level(&self) -> f64 {
        let count = self.shown.len();
        if count == 0 {
            return 0.0;
        }
        let low = ((count as f64 * 0.08).round() as usize).max(1).min(count);
        self.shown[..low].iter().sum::<f64>() / low as f64
    }

    fn beat_bass_level(&self) -> f64 {
        let count = self.target.len();
        if count == 0 {
            return 0.0;
        }
        let low = ((count as f64 * 0.08).round() as usize).max(1).min(count);
        self.target[..low].iter().sum::<f64>() / low as f64
    }

    /// 写入当前画布的像素范围与环半径，粒子飞出这块矩形才移除。
    pub fn set_view(&mut self, view: ViewBounds) {
        self.view = view;
    }

    /// 平滑后的低频能量（0~1）。
    pub fn bass(&self) -> f32 {
        self.bass
    }

    /// 中心圆使用的低频能量：最外 4 根条的平均值。
    ///
    /// 必须和 `viz.rs` 里中心同心环的取值一致，封面才能和中心圆
    /// 同步起伏（`viz::center_scale`）。
    pub fn center_bass(&self) -> f32 {
        self.center_bass
    }

    fn center_bass_level(&self) -> f32 {
        let count = self.shown.len().min(4);
        if count == 0 {
            return 0.0;
        }
        self.shown[..count].iter().sum::<f64>() as f32 / count as f32
    }

    /// 已检测到的鼓点次数。
    #[cfg(test)]
    pub fn beats(&self) -> u64 {
        self.beats
    }

    /// 从当前响亮的条尖持续飘出小粒子（参考 VisualSpectrum 的 emit）。
    fn emit(&mut self, dt: f32, config: &VisualizerConfig) {
        let count = self.shown.len();
        // 鼓点爆发开启时给爆发留出空间：持续粒子先到软上限就让路，
        // 避免高 BPM 快速打满粒子池后爆发时有时无。
        let soft_cap = if config.burst {
            (MAX_PARTICLES as f32 * 0.62) as usize
        } else {
            MAX_PARTICLES
        };
        if count == 0 || self.particles.len() >= soft_cap {
            return;
        }
        let density = config.particle_amount.clamp(0.0, 2.5);
        if density <= 0.0 {
            self.emit_carry = 0.0;
            return;
        }
        // 旧实现按 Tick 固定发射，120fps 下粒子量会翻倍；改成按时间累积。
        let base = (4.0 + count as f32 * 0.06) * (1.0 + self.lyric_boost * 1.6);
        let attempts_per_second = base * density * 60.0;
        self.emit_carry =
            (self.emit_carry + attempts_per_second * dt).min(MAX_SPAWN_PER_TICK as f32 * 3.0);
        let attempts = self.emit_carry.floor() as usize;
        self.emit_carry -= attempts as f32;
        if attempts == 0 {
            return;
        }
        let speed_scale = config.particle_speed.clamp(0.2, 4.0);
        let life_scale = config.particle_life.clamp(0.2, 4.0);
        // 与 scene 一致：条高超过 100% 时底座收到圆心，粒子也从内圈往外飘。
        let height = config.height.clamp(HEIGHT_RANGE.0, HEIGHT_RANGE.1);
        let radius_base = (1.0 - height).max(0.0);

        for _ in 0..attempts {
            let index = self.rng.range(count);
            let value = self.shown[index];
            if self.rng.range_f32(0.0, 1.0) as f64 > value * value * 0.9 + 0.02 {
                continue;
            }
            if self.particles.len() >= soft_cap {
                break;
            }
            let angle = index as f32 / count as f32 * TAU as f32 + self.rotation
                - std::f32::consts::FRAC_PI_2;
            self.particles.push(Particle {
                angle: angle + self.rng.range_f32(-0.025, 0.025),
                // 起点在内圈到条尖之间，与参考项目的 radius_base + max_len * value 等价。
                radius: radius_base + height * value as f32,
                speed: (0.06 + value as f32 * 0.30 + self.rng.range_f32(0.0, 0.09)) * speed_scale,
                life: 0.0,
                ttl: self.rng.range_f32(0.7, 1.8) * life_scale,
                size: self.rng.range_f32(0.8, 2.4),
                color_t: index as f32 / count as f32,
            });
        }
    }

    fn detect_beat(&mut self, dt: f32, config: &VisualizerConfig, bass: f64) {
        let sens = config.sensitivity.clamp(0.0, 1.0) as f64;
        let base_refractory = (0.36 + (0.07 - 0.36) * sens) as f32;
        // 高 BPM：按最近拍间隔收紧不应期，避免漏拍或连续误触发。
        let refractory = if self.beat_interval > 0.0 {
            // 高灵敏度下 base_refractory 可能低于 0.09，下限不能超过上限。
            let lower = 0.09_f32.min(base_refractory);
            (self.beat_interval * 0.62).clamp(lower, base_refractory)
        } else {
            base_refractory
        };
        self.since_beat += dt;

        // 第一帧先建立当前歌曲的低频基线；静音后的第一下鼓点仍按上升沿检测。
        if !self.beat_seeded {
            self.beat_seeded = true;
            self.bass_avg = bass;
            self.bass_dev = 0.0;
            self.prev_bass = bass;
        }

        // 每首歌 / 每段的低频响度和动态范围不同：阈值 = 自适应基线 +
        // 自适应波动幅度，而不是写死的倍率；同时要求电平从下往上穿越阈值，
        // 避免长音 / 持续鼓点期间反复触发。
        let deviation_gain = 1.75 - 1.15 * sens;
        let min_gap = self.bass_avg * (0.10 - 0.05 * sens);
        let gap = (self.bass_dev * deviation_gain).max(min_gap);
        let threshold = self.bass_avg + gap;
        let floor = (self.bass_avg * 0.25).max(0.08);
        let rising_cross = bass > threshold
            && self.prev_bass <= threshold
            && bass > self.prev_bass
            && bass > floor;

        // 持续重低频（如 EDM sub-bass）下电平不一定掉回阈值以下，
        // 用归一化后的上升幅度补充 onset 检测，仍按歌曲自身的波动自适应。
        let attack_k = (1.0 - (-BEAT_ATTACK_RATE * dt as f64).exp()).max(0.3);
        let onset = (bass - self.prev_bass) / attack_k;
        let onset_gap = (self.bass_dev * deviation_gain * 0.75)
            .max(self.bass_avg * (0.12 - 0.06 * sens))
            .max(0.04);
        let onset_hit = onset > onset_gap && bass > self.prev_bass && bass > floor;

        if (rising_cross || onset_hit) && self.since_beat > refractory {
            let beat_gap = self.since_beat;
            if beat_gap >= 0.09 && beat_gap < 2.0 {
                self.beat_interval = if self.beat_interval <= 0.0 {
                    beat_gap
                } else {
                    self.beat_interval + (beat_gap - self.beat_interval) * 0.25
                };
            }
            self.since_beat = 0.0;
            self.beats += 1;
            self.spawn_burst(config);
        }

        // 高 BPM 时参考线和波动估计跟得更快，避免连续鼓点抬高基线导致漏拍。
        let urgency = if self.beat_interval > 0.0 {
            ((0.55 - self.beat_interval) / 0.35).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let follow = (dt as f64 * (1.5 + 2.2 * f64::from(urgency))).min(1.0);
        let deviation = (bass - self.bass_avg).abs();
        let dev_follow = (dt as f64 * (2.0 + 1.5 * f64::from(urgency))).min(1.0);
        self.bass_avg += (bass - self.bass_avg) * follow;
        self.bass_dev += (deviation - self.bass_dev) * dev_follow;
        self.prev_bass = bass;
    }

    /// 鼓点爆发：像参考项目一样从环心附近向四周喷出。
    fn spawn_burst(&mut self, config: &VisualizerConfig) {
        let count = self.shown.len().max(1);
        let sens = config.sensitivity.clamp(0.0, 1.0);
        // 高 BPM 下拍点更密，按拍间隔减少单次爆发粒子数，
        // 让单位时间粒子量保持稳定，而不是很快顶满粒子池。
        let tempo_scale = if self.beat_interval > 0.0 {
            (self.beat_interval / 0.5).clamp(0.45, 1.0)
        } else {
            1.0
        };
        let total = ((28.0 + 68.0 * sens) * tempo_scale).round() as usize;
        let spawn = total
            .min(MAX_BURST)
            .min(MAX_PARTICLES.saturating_sub(self.particles.len()));
        let speed_scale = config.burst_speed.clamp(0.2, 4.0);
        let life_scale = config.burst_life.clamp(0.2, 4.0);

        for _ in 0..spawn {
            let ttl = self.rng.range_f32(0.6, 1.5) * life_scale;
            // 归一化到“环半径”的速度：参考项目是 max_radius / ttl * 1.15。
            let speed = (1.5 / ttl.max(0.1)) * 1.15 * speed_scale;
            let index = self.rng.range(count);
            self.particles.push(Particle {
                angle: self.rng.range_f32(0.0, TAU as f32),
                radius: self.rng.range_f32(0.0, 0.03),
                speed,
                life: 0.0,
                ttl,
                size: self.rng.range_f32(1.4, 3.8),
                color_t: index as f32 / count as f32,
            });
        }
    }

    fn update_particles(&mut self, dt: f32) {
        for particle in &mut self.particles {
            particle.life += dt;
            // 速度单位是「每秒多少个环半径」，与画布大小无关。
            particle.radius += particle.speed * dt;
            particle.angle += dt * 0.15;
        }

        // 粒子按寿命淡出（`progress` 控制 alpha），到期就移除；
        // 如果它提前飞出窗口，也直接裁掉——屏幕外没有继续模拟的必要。
        // 留 12px 余量，避免在屏幕里最后一刻看到硬切。
        const MARGIN: f32 = 12.0;
        let view = self.view;
        self.particles.retain(|particle| {
            if particle.life >= particle.ttl {
                return false;
            }
            if !view.ready() {
                return true;
            }
            let (sin, cos) = particle.angle.sin_cos();
            let x = view.center[0] + cos * particle.radius * view.radius_outer;
            let y = view.center[1] + sin * particle.radius * view.radius_outer;
            x > -MARGIN && x < view.width + MARGIN && y > -MARGIN && y < view.height + MARGIN
        });
    }
}

impl Default for RingScene {
    fn default() -> Self {
        Self::new()
    }
}

/// 把任意长度的频段重采样到 `count` 根（线性插值）。
#[cfg(test)]
pub fn resample(bands: &[f64], count: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(count);
    resample_into(bands, count, &mut out);
    out
}

/// 同 [`resample`]，结果写进复用缓冲。
pub fn resample_into(bands: &[f64], count: usize, out: &mut Vec<f64>) {
    out.clear();
    out.resize(count, 0.0);
    if bands.is_empty() || count == 0 {
        return;
    }
    if bands.len() == count {
        out.copy_from_slice(bands);
        return;
    }
    if bands.len() == 1 {
        out.fill(bands[0]);
        return;
    }
    if count == 1 {
        out[0] = bands[bands.len() - 1];
        return;
    }

    let n = bands.len();
    for (i, slot) in out.iter_mut().enumerate() {
        let position = i as f64 / (count - 1) as f64 * (n - 1) as f64;
        let lo = position.floor() as usize;
        let hi = (lo + 1).min(n - 1);
        let k = position - lo as f64;
        *slot = bands[lo] + (bands[hi] - bands[lo]) * k;
    }
}

/// 很小的 xorshift，避免为了粒子引入 rand。
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn range(&mut self, max: usize) -> usize {
        if max == 0 {
            0
        } else {
            (self.next() % max as u64) as usize
        }
    }

    fn range_f32(&mut self, lo: f32, hi: f32) -> f32 {
        let unit = (self.next() >> 11) as f32 / (1u64 << 53) as f32;
        lo + (hi - lo) * unit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn particles_emit_only_when_enabled() {
        let loud = [0.9; 72];

        let config = VisualizerConfig::default();
        let mut scene = RingScene::new();
        for _ in 0..40 {
            scene.update(0.016, &loud, &config);
        }
        assert!(!scene.particles.is_empty(), "开启粒子时应当有持续发射");

        let config = VisualizerConfig {
            particles: false,
            burst: false,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..40 {
            scene.update(0.016, &loud, &config);
        }
        assert!(scene.particles.is_empty(), "关闭持续粒子后不应再生成");
    }

    #[test]
    fn lyric_excite_boosts_and_decays() {
        let config = VisualizerConfig::default();
        let mut scene = RingScene::new();
        scene.lyric_excite(0.9, &config);
        assert!(scene.lyric_boost() > 0.5);
        assert!(!scene.particles.is_empty());
        for _ in 0..200 {
            scene.update(0.05, &[0.0; 72], &config);
        }
        assert!(scene.lyric_boost() < 0.01);
    }

    #[test]
    fn burst_toggle_controls_drum_detection() {
        let run = |burst: bool| {
            let config = VisualizerConfig {
                burst,
                sensitivity: 0.8,
                ..VisualizerConfig::default()
            };
            let mut scene = RingScene::new();
            // 先安静一阵让低频参考线落低，再来一记骤升。
            for _ in 0..10 {
                scene.update(0.05, &[0.02; 72], &config);
            }
            for _ in 0..8 {
                scene.update(0.05, &[1.0; 72], &config);
            }
            scene.beats()
        };

        assert_eq!(run(false), 0, "关闭鼓点爆发后不应检测鼓点");
        assert!(run(true) > 0, "开启后低频骤升应当触发鼓点");
    }

    #[test]
    fn drum_detection_adapts_to_quiet_and_loud_songs() {
        let run = |base: f64, kick: f64| {
            let config = VisualizerConfig {
                particles: false,
                burst: true,
                sensitivity: 0.6,
                ..VisualizerConfig::default()
            };
            let mut scene = RingScene::new();
            // 先让这一首的基线稳定下来，再给一记相对鼓点。
            for _ in 0..180 {
                scene.update(0.016, &[base; 72], &config);
            }
            let before = scene.beats();
            for _ in 0..3 {
                scene.update(0.016, &[kick; 72], &config);
            }
            for _ in 0..30 {
                scene.update(0.016, &[base; 72], &config);
            }
            scene.beats() - before
        };

        assert!(run(0.10, 0.30) > 0, "安静歌曲的相对鼓点应能触发");
        assert!(run(0.60, 0.80) > 0, "响亮歌曲的相对鼓点应能触发");
    }

    #[test]
    fn high_sensitivity_does_not_panic_in_refractory_clamp() {
        let config = VisualizerConfig {
            particles: false,
            burst: true,
            sensitivity: 1.0,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        scene.beat_interval = 0.1;
        scene.detect_beat(0.016, &config, 0.5);
    }

    #[test]
    fn steady_bass_does_not_retrigger_beats() {
        let config = VisualizerConfig {
            particles: false,
            burst: true,
            sensitivity: 0.8,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..300 {
            scene.detect_beat(0.016, &config, 0.6);
        }
        let before = scene.beats();
        for _ in 0..300 {
            scene.detect_beat(0.016, &config, 0.6);
        }
        assert_eq!(scene.beats(), before, "稳定的低频长音不应反复触发鼓点");
    }

    #[test]
    fn onset_still_detects_beats_while_bass_stays_loud() {
        let config = VisualizerConfig {
            particles: false,
            burst: true,
            sensitivity: 0.8,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..200 {
            scene.detect_beat(0.016, &config, 0.8);
        }
        // 第一下鼓点把电平抬到高位。
        scene.detect_beat(0.016, &config, 0.95);
        // 等过不应期，但电平仍维持在高位，没有掉回阈值以下。
        for _ in 0..12 {
            scene.detect_beat(0.016, &config, 0.95);
        }
        let before = scene.beats();
        // 高位上再叠一下上升，仍需能检测到。
        scene.detect_beat(0.016, &config, 1.0);
        assert_eq!(scene.beats(), before + 1, "持续重低频下的 onset 应能触发");
        // 保持高位不应重复触发。
        for _ in 0..100 {
            scene.detect_beat(0.016, &config, 1.0);
        }
        assert_eq!(scene.beats(), before + 1, "保持高位不应重复触发");
    }

    #[test]
    fn reset_clears_adaptive_beat_state() {
        let config = VisualizerConfig {
            particles: false,
            burst: true,
            sensitivity: 0.6,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..200 {
            scene.update(0.016, &[0.8; 72], &config);
        }
        assert!(scene.bass_avg > 0.5);

        scene.reset();
        assert_eq!(scene.bass_avg, 0.0);
        assert_eq!(scene.bass_dev, 0.0);
        assert_eq!(scene.prev_bass, 0.0);
        assert!(!scene.beat_seeded);

        // 重置换曲后按新歌的安静基线重新学习，再给一记鼓点仍能触发。
        for _ in 0..120 {
            scene.update(0.016, &[0.05; 72], &config);
        }
        let before = scene.beats();
        for _ in 0..3 {
            scene.update(0.016, &[0.25; 72], &config);
        }
        assert!(scene.beats() > before, "重置后新歌曲的鼓点应能正常触发");
    }

    #[test]
    fn continuous_particles_can_be_off_while_burst_still_works() {
        let config = VisualizerConfig {
            particles: false,
            burst: true,
            sensitivity: 0.9,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..10 {
            scene.update(0.05, &[0.02; 72], &config);
        }
        for _ in 0..8 {
            scene.update(0.05, &[1.0; 72], &config);
        }
        assert!(scene.beats() > 0);
        assert!(!scene.particles.is_empty(), "鼓点爆发应当仍然喷出粒子");
    }

    #[test]
    fn burst_life_scales_particle_ttl() {
        let run = |life: f32| {
            let config = VisualizerConfig {
                particles: false,
                burst: true,
                burst_life: life,
                sensitivity: 0.9,
                ..VisualizerConfig::default()
            };
            let mut scene = RingScene::new();
            for _ in 0..10 {
                scene.update(0.05, &[0.02; 72], &config);
            }
            for _ in 0..8 {
                scene.update(0.05, &[1.0; 72], &config);
            }
            scene
                .particles
                .iter()
                .map(|particle| particle.ttl)
                .fold(0.0, f32::max)
        };

        assert!(run(2.0) > run(0.5), "爆发寿命倍数应当影响粒子存活时间");
    }

    #[test]
    fn particle_density_scales_continuous_emission() {
        let run = |amount: f32| {
            let config = VisualizerConfig {
                particles: true,
                burst: false,
                particle_amount: amount,
                ..VisualizerConfig::default()
            };
            let mut scene = RingScene::new();
            for _ in 0..30 {
                scene.update(0.04, &[0.9; 72], &config);
            }
            scene.particles.len()
        };

        assert_eq!(run(0.0), 0, "密度为 0 时不应发射音条粒子");
        assert!(run(2.0) > run(0.5), "密度越大持续粒子越多");
    }

    #[test]
    fn bass_energy_follows_low_bands() {
        let config = VisualizerConfig {
            particles: false,
            burst: false,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..20 {
            scene.update(0.04, &[0.9; 72], &config);
        }
        assert!(scene.bass() > 0.5, "低频能量应当跟随响亮的低频段");

        for _ in 0..60 {
            scene.update(0.04, &[0.0; 72], &config);
        }
        assert!(scene.bass() < 0.1, "静音后低频能量应当回落");
    }

    #[test]
    fn center_bass_averages_the_outer_four_bars() {
        let mut scene = RingScene::new();
        scene.shown = vec![0.0; 72];
        scene.shown[..4].copy_from_slice(&[0.8, 0.4, 0.0, 0.0]);
        assert!((scene.center_bass_level() - 0.3).abs() < 1e-6);

        // 后面的条不参与：中心圆只看最外 4 根。
        scene.shown[10] = 1.0;
        assert!((scene.center_bass_level() - 0.3).abs() < 1e-6);

        scene.shown.clear();
        assert_eq!(scene.center_bass_level(), 0.0);
    }

    #[test]
    fn center_bass_is_smoothed_between_frames() {
        let config = VisualizerConfig {
            particles: false,
            burst: false,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..30 {
            scene.update(0.016, &[1.0; 72], &config);
        }
        let high = scene.center_bass();
        assert!(high > 0.5);
        scene.update(0.016, &[0.0; 72], &config);
        assert!(scene.center_bass() < high, "应当开始回落");
        assert!(scene.center_bass() > 0.2, "不能一帧跳回 0");
    }

    #[test]
    fn high_tempo_bursts_respect_particle_budget() {
        let config = VisualizerConfig {
            particles: false,
            burst: true,
            sensitivity: 0.8,
            ..VisualizerConfig::default()
        };
        let mut slow = RingScene::new();
        slow.beat_interval = 0.5;
        slow.spawn_burst(&config);
        let mut fast = RingScene::new();
        fast.beat_interval = 0.25;
        fast.spawn_burst(&config);
        assert!(
            fast.particles.len() < slow.particles.len(),
            "高 BPM 单次爆发应当更克制：{} vs {}",
            fast.particles.len(),
            slow.particles.len()
        );
    }

    #[test]
    fn particles_are_removed_early_when_they_leave_the_canvas() {
        let mut scene = RingScene::new();
        scene.set_view(ViewBounds {
            width: 800.0,
            height: 600.0,
            center: [400.0, 300.0],
            radius_outer: 200.0,
        });
        // 半径 3.0 = 600px，早已越过右边界；寿命还没到也应当移除。
        scene.particles = vec![
            Particle {
                angle: 0.0,
                radius: 1.0,
                speed: 0.0,
                life: 0.1,
                ttl: 5.0,
                size: 1.5,
                color_t: 0.0,
            },
            Particle {
                angle: 0.0,
                radius: 3.0,
                speed: 0.0,
                life: 0.1,
                ttl: 5.0,
                size: 1.5,
                color_t: 0.0,
            },
        ];

        scene.update_particles(0.016);

        assert_eq!(scene.particles.len(), 1, "只有飞出画布的粒子被移除");
        assert!(scene.particles[0].radius < 2.0);
    }

    #[test]
    fn particles_still_expire_after_their_lifetime() {
        let mut scene = RingScene::new();
        scene.set_view(ViewBounds {
            width: 800.0,
            height: 600.0,
            center: [400.0, 300.0],
            radius_outer: 200.0,
        });
        // 还在画布内，但已经超过寿命：移除（此时 alpha 也已经淡到 0）。
        scene.particles.push(Particle {
            angle: 0.0,
            radius: 1.0,
            speed: 0.0,
            life: 0.6,
            ttl: 0.5,
            size: 1.5,
            color_t: 0.0,
        });

        scene.update_particles(0.016);
        assert!(scene.particles.is_empty());
    }

    #[test]
    fn particles_fall_back_to_ttl_without_a_view() {
        let mut scene = RingScene::new();
        scene.particles.push(Particle {
            angle: 0.0,
            radius: 0.5,
            speed: 0.0,
            life: 2.0,
            ttl: 0.5,
            size: 1.0,
            color_t: 0.0,
        });
        scene.update_particles(0.016);
        assert!(scene.particles.is_empty(), "没有画布信息时按 ttl 兜底");
    }

    #[test]
    fn resample_matches_length_and_endpoints() {
        let bands = vec![0.0, 0.5, 1.0];
        let out = resample(&bands, 5);
        assert_eq!(out.len(), 5);
        assert!((out[0] - 0.0).abs() < 1e-9);
        assert!((out[4] - 1.0).abs() < 1e-9);
        assert!((out[2] - 0.5).abs() < 1e-9);
    }

    #[test]
    fn empty_input_decays_instead_of_panicking() {
        let config = VisualizerConfig::default();
        let mut scene = RingScene::new();
        scene.update(0.04, &[], &config);
        assert_eq!(scene.shown.len(), config.bars as usize);
        assert!(scene.shown.iter().all(|value| *value == 0.0));
    }

    #[test]
    fn rotation_advances_with_time() {
        let config = VisualizerConfig::default();
        let mut scene = RingScene::new();
        scene.update(0.5, &[0.5; 8], &config);
        assert!(scene.rotation > 0.0);
    }

    #[test]
    fn levels_stay_in_unit_range() {
        let config = VisualizerConfig {
            intensity: 2.0,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        for _ in 0..40 {
            scene.update(0.04, &[1.2; 72], &config);
        }
        assert!(scene.shown.iter().all(|value| (0.0..=1.0).contains(value)));
    }

    #[test]
    fn bar_count_follows_config() {
        let config = VisualizerConfig {
            bars: 128,
            ..VisualizerConfig::default()
        };
        let mut scene = RingScene::new();
        scene.update(0.04, &[0.4; 64], &config);
        assert_eq!(scene.shown.len(), 128);
        assert_eq!(scene.trail.len(), 128);
    }
}
