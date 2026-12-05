//! Trails, as in the Java sketch's `trails` setting: off, a crumb at every
//! cell, or one crumb at the centre of mass, added each time a sample is taken
//! (or each phase, with "every phase" on). Crumbs live in a ring buffer of a
//! set number of points; the renderer copies over only what is new.

use salt_gpu::points::Point;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrailMode {
    Off,
    EveryCell,
    CenterOfMass,
}

impl TrailMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::EveryCell,
            Self::EveryCell => Self::CenterOfMass,
            Self::CenterOfMass => Self::Off,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::EveryCell => "every cell",
            Self::CenterOfMass => "center of mass",
        }
    }
}

/// Settings the sim thread stamps on each sample. A new `epoch` clears the trail.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrailSettings {
    pub mode: TrailMode,
    pub capacity: usize,
    pub epoch: u64,
}

pub struct Trail {
    pub settings: TrailSettings,
    /// Crumbs as (x, y, z, sample number); slot `total % capacity` is next.
    pub buf: Vec<[f32; 4]>,
    /// Crumbs ever written since the last clear.
    pub total: u64,
    /// Samples that added crumbs since the last clear.
    pub seq: u32,
}

impl Trail {
    pub fn new(settings: TrailSettings) -> Self {
        Self { settings, buf: Vec::new(), total: 0, seq: 0 }
    }

    /// Samples spanned by the crumbs currently held, for the age fade.
    pub fn span(&self) -> f32 {
        let oldest = if self.buf.len() < self.settings.capacity {
            self.buf.first()
        } else {
            self.buf.get((self.total % self.settings.capacity as u64) as usize)
        };
        oldest.map_or(1.0, |o| (self.seq as f32 - o[3]).max(1.0))
    }

    fn push(&mut self, p: [f32; 4]) {
        let cap = self.settings.capacity.max(1);
        if self.buf.len() < cap {
            self.buf.push(p);
        } else {
            self.buf[(self.total % cap as u64) as usize] = p;
        }
        self.total += 1;
    }

    /// Apply the sample's settings, then add its crumbs.
    pub fn add(&mut self, settings: TrailSettings, points: &[Point]) {
        if settings != self.settings {
            *self = Trail::new(settings);
        }
        if settings.mode == TrailMode::Off || points.is_empty() {
            return;
        }
        self.seq += 1;
        let s = self.seq as f32;
        match settings.mode {
            TrailMode::Off => {}
            TrailMode::EveryCell => {
                for p in points {
                    self.push([p.x as f32, p.y as f32, p.z as f32, s]);
                }
            }
            TrailMode::CenterOfMass => {
                let c = center_of_mass(points);
                self.push([c[0], c[1], c[2], s]);
            }
        }
    }
}

/// Plain mean of the cell positions, as the Java sketch's `addCOMTrail`. Like
/// the original, a body crossing the wrap makes the crumb jump.
fn center_of_mass(points: &[Point]) -> [f32; 3] {
    let mut acc = [0f64; 3];
    for p in points {
        acc[0] += p.x as f64;
        acc[1] += p.y as f64;
        acc[2] += p.z as f64;
    }
    let n = points.len().max(1) as f64;
    [(acc[0] / n) as f32, (acc[1] / n) as f32, (acc[2] / n) as f32]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn com_is_the_mean() {
        let pts = [Point { x: 2, y: 0, z: -4, state: 1 }, Point { x: 4, y: 6, z: 0, state: 1 }];
        assert_eq!(center_of_mass(&pts), [3.0, 3.0, -2.0]);
    }

    #[test]
    fn ring_overwrites_oldest() {
        let s = TrailSettings { mode: TrailMode::CenterOfMass, capacity: 3, epoch: 0 };
        let mut t = Trail::new(s);
        let p = [Point { x: 1, y: 2, z: 3, state: 1 }];
        for _ in 0..5 {
            t.add(s, &p);
        }
        assert_eq!((t.buf.len(), t.total, t.seq), (3, 5, 5));
        assert_eq!(t.span(), 2.0); // holds samples 3..=5
    }
}
