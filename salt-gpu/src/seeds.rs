//! Starting configurations from the Java rules, plus a random gas for benchmarks.

use crate::{Dims, Lattice};

/// `Rule2.addCircular` / `Rule5.addCircular` (they differ only in the last cell).
fn add_circular(l: &mut Lattice, x: i32, y: i32, z: i32, d: i32, last_dz: i32) {
    let (mut j, mut k) = (0, 0);
    for i in 0..d {
        l.set(x - j, y - k, z, 1);
        if i % 2 == 0 {
            j += 2;
            k += 1;
        } else {
            j += 1;
            k += 2;
        }
    }
    l.set(x + 1, y, z + last_dz, 1);
}

/// `Rule2.initConfig`.
pub fn rule2(dims: Dims) -> Lattice {
    let mut l = Lattice::new(dims);
    add_circular(&mut l, 10, 10, 10, 20, -2);
    l
}

/// `Rule1.initConfig` (BusyBox).
pub fn rule1(dims: Dims) -> Lattice {
    let mut l = Lattice::new(dims);
    add_circular(&mut l, 10, 10, 10, 10, -2);
    l
}

/// `Rule5.initConfig`: 32 long chains side by side.
pub fn rule5(dims: Dims) -> Lattice {
    let mut l = Lattice::new(dims);
    for i in 0..32 {
        add_circular(&mut l, -64 + i * 8, 0, 0, 64, 0);
    }
    l
}

/// Base `Rule.initConfig`: a lattice of knight-offset pairs plus a few strays.
pub fn lattice(dims: Dims) -> Lattice {
    let mut l = Lattice::new(dims);
    let n = 20;
    for x in (-n..n).step_by(2) {
        for y in (-n..n).step_by(2) {
            for z in (-n..n).step_by(2) {
                l.set(x, y, z, 1);
                l.set(x + 2, y + 1, z, 1);
            }
        }
    }
    for (x, y, z) in [(0, 0, 0), (1, 2, 0), (3, 3, 0), (3, 5, 1), (3, 6, 3)] {
        l.set(x, y, z, 1);
    }
    l
}

/// Every cell occupied with probability `density`, state +1 or (if `bipolar`) ±1.
pub fn random(dims: Dims, density: f64, bipolar: bool, seed: u64) -> Lattice {
    let mut l = Lattice::new(dims);
    let threshold = (density.clamp(0.0, 1.0) * u32::MAX as f64) as u64;
    let mut s = seed.wrapping_mul(0x9e3779b97f4a7c15) | 1;
    for c in l.cells.iter_mut() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        if (s & 0xffff_ffff) < threshold {
            *c = if bipolar && (s >> 40) & 1 == 1 { -1 } else { 1 };
        }
    }
    l
}

pub fn by_name(name: &str, dims: Dims, density: f64, seed: u64) -> Option<Lattice> {
    Some(match name {
        "rule1" => rule1(dims),
        "rule2" => rule2(dims),
        "rule5" => rule5(dims),
        "lattice" => lattice(dims),
        "random" => random(dims, density, false, seed),
        "random2" => random(dims, density, true, seed),
        _ => return None,
    })
}
