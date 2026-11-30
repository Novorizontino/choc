//! `feTurbulence type="fractalNoise"`, ported from the reference code of the SVG 1.1 spec
//! (section 15.21) so the gel bends the backdrop with the same noise field as the web filter
//! (`baseFrequency="0.006 0.009" numOctaves="2" seed="11"`). No stitching.

use std::sync::LazyLock;

const B_SIZE: usize = 0x100;
const BM: i64 = 0xff;
const PERLIN_N: f64 = 4096.0;
const RAND_M: i64 = 2_147_483_647;
const RAND_A: i64 = 16_807;
const RAND_Q: i64 = 127_773;
const RAND_R: i64 = 2_836;

/// Seed of the web filter.
pub const SEED: i64 = 11;

/// The lattice of one seed: permutation and the gradients of the 4 color channels.
pub struct Lattice {
  selector: [usize; B_SIZE + B_SIZE + 2],
  gradient: [[[f64; 2]; B_SIZE + B_SIZE + 2]; 4],
}

static WEB: LazyLock<Lattice> = LazyLock::new(|| Lattice::new(SEED));

/// The lattice of the web filter's seed (built once).
pub fn web() -> &'static Lattice {
  &WEB
}

fn setup_seed(mut seed: i64) -> i64 {
  if seed <= 0 {
    seed = -(seed % (RAND_M - 1)) + 1;
  }
  seed.min(RAND_M - 1)
}

fn random(seed: i64) -> i64 {
  let r = RAND_A * (seed % RAND_Q) - RAND_R * (seed / RAND_Q);
  if r <= 0 { r + RAND_M } else { r }
}

impl Lattice {
  pub fn new(seed: i64) -> Self {
    let mut seed = setup_seed(seed);
    let mut selector = [0usize; B_SIZE + B_SIZE + 2];
    let mut gradient = [[[0f64; 2]; B_SIZE + B_SIZE + 2]; 4];
    for g in gradient.iter_mut() {
      for (i, sel) in selector.iter_mut().enumerate().take(B_SIZE) {
        *sel = i;
        for v in g[i].iter_mut() {
          seed = random(seed);
          *v = ((seed % (B_SIZE as i64 * 2)) - B_SIZE as i64) as f64 / B_SIZE as f64;
        }
        let s = (g[i][0] * g[i][0] + g[i][1] * g[i][1]).sqrt();
        // The reference divides unconditionally; a (0, 0) gradient never comes up with seed 11,
        // but keep other seeds finite.
        if s > 0.0 {
          g[i][0] /= s;
          g[i][1] /= s;
        }
      }
    }
    let mut i = B_SIZE - 1;
    while i > 0 {
      seed = random(seed);
      let j = (seed % B_SIZE as i64) as usize;
      selector.swap(i, j);
      i -= 1;
    }
    for i in 0..B_SIZE + 2 {
      selector[B_SIZE + i] = selector[i];
      for g in gradient.iter_mut() {
        g[B_SIZE + i] = g[i];
      }
    }
    Lattice { selector, gradient }
  }

  fn noise2(&self, channel: usize, x: f64, y: f64) -> f64 {
    let t = x + PERLIN_N;
    let bx0 = (t as i64 & BM) as usize;
    let bx1 = (bx0 + 1) & BM as usize;
    let rx0 = t - (t as i64) as f64;
    let rx1 = rx0 - 1.0;
    let t = y + PERLIN_N;
    let by0 = (t as i64 & BM) as usize;
    let by1 = (by0 + 1) & BM as usize;
    let ry0 = t - (t as i64) as f64;
    let ry1 = ry0 - 1.0;
    let i = self.selector[bx0];
    let j = self.selector[bx1];
    let b00 = self.selector[i + by0];
    let b10 = self.selector[j + by0];
    let b01 = self.selector[i + by1];
    let b11 = self.selector[j + by1];
    let sx = rx0 * rx0 * (3.0 - 2.0 * rx0);
    let sy = ry0 * ry0 * (3.0 - 2.0 * ry0);
    let g = &self.gradient[channel];
    let lerp = |t: f64, a: f64, b: f64| a + t * (b - a);
    let u = rx0 * g[b00][0] + ry0 * g[b00][1];
    let v = rx1 * g[b10][0] + ry0 * g[b10][1];
    let a = lerp(sx, u, v);
    let u = rx0 * g[b01][0] + ry1 * g[b01][1];
    let v = rx1 * g[b11][0] + ry1 * g[b11][1];
    let b = lerp(sx, u, v);
    lerp(sy, a, b)
  }

  /// The fractalNoise color value (0..1) of `channel` (0 R, 1 G, 2 B, 3 A) at `(x, y)` in the
  /// filter's user space (CSS px).
  pub fn fractal(&self, channel: usize, x: f64, y: f64, freq: (f64, f64), octaves: u32) -> f64 {
    let (mut vx, mut vy) = (x * freq.0, y * freq.1);
    let mut sum = 0.0;
    let mut ratio = 1.0;
    for _ in 0..octaves {
      sum += self.noise2(channel, vx, vy) / ratio;
      vx *= 2.0;
      vy *= 2.0;
      ratio *= 2.0;
    }
    ((sum + 1.0) / 2.0).clamp(0.0, 1.0)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const FREQ: (f64, f64) = (0.006, 0.009);

  #[test]
  fn deterministic_for_a_seed() {
    let a = Lattice::new(SEED);
    let b = Lattice::new(SEED);
    for (x, y) in [(3.5, 7.25), (120.0, 40.5), (999.9, 13.1)] {
      assert_eq!(a.fractal(0, x, y, FREQ, 2), b.fractal(0, x, y, FREQ, 2));
      assert_eq!(a.fractal(1, x, y, FREQ, 2), web().fractal(1, x, y, FREQ, 2));
    }
    let other = Lattice::new(12);
    let differs = (0..50).any(|i| {
      let x = i as f64 * 37.0 + 0.5;
      a.fractal(0, x, x * 0.7, FREQ, 2) != other.fractal(0, x, x * 0.7, FREQ, 2)
    });
    assert!(differs, "another seed gives another field");
  }

  #[test]
  fn zero_at_lattice_points_and_in_range() {
    let l = web();
    // Lattice points (the origin) have noise 0: color 0.5.
    assert_eq!(l.fractal(0, 0.0, 0.0, FREQ, 2), 0.5);
    let mut sum = 0.0;
    let mut n = 0.0;
    for y in 0..60 {
      for x in 0..200 {
        let v = l.fractal(0, x as f64 * 5.0, y as f64 * 5.0, FREQ, 2);
        assert!((0.0..=1.0).contains(&v));
        sum += v;
        n += 1.0;
      }
    }
    let mean = sum / n;
    assert!((mean - 0.5).abs() < 0.12, "mean {mean}");
  }

  #[test]
  fn smooth_between_neighbours() {
    // At 0.006-0.009 cycles per px, neighbouring pixels differ by a tiny amount.
    let l = web();
    for x in 0..500 {
      let a = l.fractal(1, x as f64, 33.0, FREQ, 2);
      let b = l.fractal(1, x as f64 + 1.0, 33.0, FREQ, 2);
      assert!((a - b).abs() < 0.02);
    }
  }
}
