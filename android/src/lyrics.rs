//! Отступы и прокрутка текста песни. Расстояния в dp, время в миллисекундах.

use std::collections::VecDeque;
use std::sync::OnceLock;

/// Размеры шрифтов и нижний отступ в dp, предел скорости в dp/с и трение прокрутки.
pub struct Metrics {
    pub sp14: f32,
    pub sp16: f32,
    pub sp20: f32,
    pub sp24: f32,
    pub sp28: f32,
    pub bottom: f32,
    pub max_velocity: f32,
    pub friction: f32,
}

impl Metrics {
    /// Текст начинается под шапкой плеера, с тем же отступом, что у обложки.
    pub fn top(&self, width: f32, height: f32, status: f32, bars: f32) -> f32 {
        let header = status + 48f32.max(2.0 * self.sp16);
        let cover = (width - 56.0).clamp(0.0, 480.0);
        let controls = 52f32.max(self.sp24 + self.sp20) + self.sp16 + 10.0 + 64.0 + 24.0 + 16.0;
        let base = header + 24.0 + cover + 24.0 + controls;
        let wide = width >= 400.0 + 24.0 + controls + 48.0 && height >= header + 24.0 + controls + 72.0 + bars;
        if wide || height < base {
            return header + 24.0;
        }
        if height - base < bars {
            return header + 4.0;
        }
        let extras = 64f32.max(2.0 * self.sp20 + self.sp16 + 8.0) + 80.0 + 32.0 + 16.0;
        let factor = 1.0 + (height - base - 40.0 - extras) / 64.0;
        header + 24.0 * if (1.0..=2.0).contains(&factor) { factor } else { 1.0 }
    }
}

/// Скорость пальца при отпускании. Как в Compose, берём до 20 точек за последние 100 мс.
/// Пауза дольше 40 мс обрывает движение.
#[derive(Default)]
pub struct TouchVelocity {
    samples: VecDeque<(i64, f32)>,
}

impl TouchVelocity {
    /// 0 — нажатие, 1 — движение, 2 — отпускание. Скорость в dp/с нужна только в конце.
    pub fn sample(&mut self, phase: i32, time: i64, y: f32, limit: f32) -> f32 {
        if phase == 0 {
            self.samples.clear();
        }
        if phase == 2 {
            let velocity = self.estimate(time, y);
            self.samples.clear();
            return velocity.clamp(-limit, limit);
        }
        if let Some(&(last, _)) = self.samples.back() {
            if time < last {
                return 0.0;
            }
            if time - last > 40 {
                self.samples.clear();
            }
            if time == last {
                self.samples.pop_back();
            }
        }
        while self.samples.len() >= 20 || self.samples.front().is_some_and(|p| time - p.0 > 100) {
            self.samples.pop_front();
        }
        self.samples.push_back((time, y));
        0.0
    }

    fn estimate(&self, release: i64, up_y: f32) -> f32 {
        let Some(&(end, last)) = self.samples.back() else { return 0.0 };
        if self.samples.len() < 3 || !(0..=40).contains(&(release - end)) {
            return 0.0;
        }
        // Подбираем параболу y = a + b·t + c·t² по методу наименьших квадратов.
        // Время отсчитываем от последней точки, тогда b — скорость в ней.
        let (mut sx, mut sx2, mut sx3, mut sx4, mut sy, mut sxy, mut sx2y) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for &(t, y) in &self.samples {
            let x = (t - end) as f64;
            let y = (y - last) as f64;
            let xx = x * x;
            sx += x;
            sx2 += xx;
            sx3 += xx * x;
            sx4 += xx * xx;
            sy += y;
            sxy += x * y;
            sx2y += xx * y;
        }
        let n = self.samples.len() as f64;
        let a = sx2 - sx * sx / n;
        let b = sx3 - sx * sx2 / n;
        let c = sx4 - sx2 * sx2 / n;
        let det = a * c - b * b;
        if det <= 0.0 {
            return 0.0;
        }
        let v = (1000.0 * ((sxy - sx * sy / n) * c - (sx2y - sx2 * sy / n) * b) / det) as f32;
        // Палец мог сменить направление уже при отпускании. Не продолжаем прокрутку
        // в старую сторону. Порог тот же, что у перетаскивания в lyrics.slint.
        for &(_, y) in self.samples.iter().rev() {
            let delta = up_y - y;
            if delta.abs() >= 8.0 {
                if delta * v < 0.0 {
                    return 0.0;
                }
                break;
            }
        }
        v
    }
}

/// Длительность прокрутки по инерции, как у Android OverScroller.
pub fn fling_ms(velocity: f32, friction: f32) -> i32 {
    let speed = velocity.abs() as f64;
    if speed <= 1.0 || friction <= 0.0 {
        return 0;
    }
    let resistance = (386.0878_f32 * 160.0 * 0.84 * friction) as f64;
    let exponent = (0.78_f64.ln() / 0.9_f64.ln()) as f32;
    (1000.0 * (0.35 * speed / resistance).powf(1.0 / (exponent as f64 - 1.0))) as i32
}

// Таблицу смещений считаем один раз. Между соседними точками интерполируем линейно.
fn spline(t: f32) -> f32 {
    static TABLE: OnceLock<[f32; 101]> = OnceLock::new();
    let samples = TABLE.get_or_init(|| {
        let mut out = [1.0; 101];
        let mut low = 0.0;
        for (i, value) in out[..100].iter_mut().enumerate() {
            let mut high = 1.0;
            loop {
                let mid = (low + high) * 0.5;
                let error = bezier(mid, 0.175, 0.35000002) - i as f32 / 100.0;
                if error.abs() < 1e-5 {
                    *value = bezier(mid, 0.5, 1.0);
                    break;
                }
                if error < 0.0 {
                    low = mid;
                } else {
                    high = mid;
                }
            }
        }
        out
    });
    let x = t * 100.0;
    let i = (x as usize).min(99);
    samples[i] + (samples[i + 1] - samples[i]) * (x - i as f32)
}

fn bezier(t: f32, a: f32, b: f32) -> f32 {
    let u = 1.0 - t;
    t * (3.0 * u * (u * a + t * b) + t * t)
}

/// 0 — переход к следующей строке, 1 — прокрутка по инерции, 2 — возврат к текущей строке.
pub fn curve(mode: i32, t: f32) -> f32 {
    if t <= 0.0 || t >= 1.0 {
        return t.clamp(0.0, 1.0);
    }
    if mode == 2 {
        let x = 9.0 * t;
        return (1.0 - (1.0 + x) * (-x).exp()) / (1.0 - 10.0 * (-9.0_f32).exp());
    }
    if mode == 1 {
        return spline(t);
    }
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..18 {
        let m = (lo + hi) * 0.5;
        if bezier(m, 0.4, 0.2) < t {
            lo = m;
        } else {
            hi = m;
        }
    }
    bezier((lo + hi) * 0.5, 0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_margins() {
        let metrics = |scale: f32| Metrics {
            sp14: 14.0 * scale,
            sp16: 16.0 * scale,
            sp20: 20.0 * scale,
            sp24: 24.0 * scale,
            sp28: 28.0 * scale,
            bottom: 0.0,
            max_velocity: 8000.0,
            friction: 0.015,
        };
        let y = |h| metrics(1.0).top(360.0, h, 36.0, 24.0);
        // Плеер занимает 618 dp, под дополнительные элементы нужно ещё 232 dp.
        assert_eq!(y(600.0), 108.0);
        assert_eq!(y(630.0), 88.0);
        assert_eq!(y(642.0), 108.0);
        assert_eq!(y(850.0), 108.0);
        assert_eq!(y(882.0), 120.0);
        assert_eq!(y(914.0), 132.0);
        assert_eq!(y(915.0), 108.0);
        assert_eq!(metrics(1.0).top(900.0, 450.0, 0.0, 24.0), 72.0);
        assert_eq!(metrics(2.0).top(360.0, 800.0, 36.0, 24.0), 124.0);
    }

    #[test]
    fn speed_and_path() {
        assert_eq!(fling_ms(0.0, 0.015), 0);
        assert!(fling_ms(500.0, 0.015) < fling_ms(1000.0, 0.015));
        assert_eq!(fling_ms(1000.0, 0.015), fling_ms(-1000.0, 0.015));
        assert!(fling_ms(1000.0, 0.03) < fling_ms(1000.0, 0.015));

        for mode in 0..=2 {
            let mut prev = curve(mode, 0.0);
            assert_eq!(prev, 0.0);
            for i in 1..=1000 {
                let p = curve(mode, i as f32 / 1000.0);
                assert!(p >= prev && p <= 1.0);
                prev = p;
            }
            assert_eq!(prev, 1.0);
        }
    }

    #[test]
    fn speed_limit_applies_in_both_directions() {
        for dy in [-100.0, 100.0] {
            let mut v = TouchVelocity::default();
            v.sample(0, 0, 0.0, 6000.0);
            v.sample(1, 10, dy, 6000.0);
            v.sample(1, 20, 2.0 * dy, 6000.0);
            assert_eq!(v.sample(2, 21, 2.0 * dy, 6000.0), dy.signum() * 6000.0);
        }
    }

    fn release(points: &[(i64, f32)], up: (i64, f32)) -> f32 {
        let mut v = TouchVelocity::default();
        for (i, &(ms, y)) in points.iter().enumerate() {
            v.sample(if i == 0 { 0 } else { 1 }, ms, y, 8000.0);
        }
        v.sample(2, up.0, up.1, 8000.0)
    }

    #[test]
    fn steady_and_accelerating_swipes() {
        for dt in [4, 8, 10, 16, 25, 33] {
            let samples: Vec<_> = (0..30).map(|i| (i * dt, 500.0 - (i * dt) as f32 * 1.5)).collect();
            assert_eq!(release(&samples, (29 * dt + 7, samples[29].1)), -1500.0);
        }
        assert_eq!(release(&[(0, 0.0), (10, 5.0), (20, 20.0), (30, 45.0)], (35, 45.0)), 3000.0);
        assert_eq!(release(&[(0, 0.0), (10, 25.0), (20, 40.0), (30, 45.0)], (35, 45.0)), 0.0);
    }

    #[test]
    fn reversal_before_release_does_not_fling_in_the_old_direction() {
        let points = [(0, 0.0), (10, 20.0), (20, 40.0), (30, 60.0), (40, 80.0), (50, 100.0), (60, 90.0)];
        assert_eq!(release(&points, (62, 90.0)), 0.0);
        assert_eq!(release(&points[..6], (62, 90.0)), 0.0);
        assert_eq!(release(&points[..6], (62, 98.0)), 2000.0);
    }

    #[test]
    fn pause_or_reversal_stops_momentum() {
        let points = [(0, 0.0), (10, 20.0), (20, 40.0)];
        assert_eq!(release(&points, (60, 40.0)), 2000.0);
        assert_eq!(release(&points, (61, 40.0)), 0.0);
        assert_eq!(release(&points, (25, 20.0)), 0.0);
        assert_eq!(release(&[(0, 0.0), (10, 10.0), (51, 100.0), (61, 110.0)], (62, 110.0)), 0.0);
        assert_eq!(release(&[(0, 0.0), (10, 10.0), (10, 10.0)], (15, 10.0)), 0.0);
        assert_eq!(release(&[(0, 0.0), (3, 60.0), (6, 120.0)], (9, 120.0)), 8000.0);
    }
}
