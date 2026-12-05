//! Bit-packed lattice: 64 cells along x per `u64`, so one word-wide pass of
//! bitwise logic updates 64 cells. Plane 0 is occupancy; further planes hold the
//! state value (plane 1: sign, planes 2..: bits of |state| - 1). A seed of only
//! +1 cells needs just plane 0. Swaps move every plane with the same mask.
//!
//! With `E_d` the proposed-edge bits (see lib.rs) and
//! `single_d(P) = E_d(P) & !(other three edges of P)`, a passive cell `A` swaps
//! with `A + d` when `single_d(A) & single_{-d}(A + d)`. The update is a gather
//! from the previous buffer into the next one.
//!
//! This module holds the CPU version and the packing helpers shared with the
//! GPU engines; the kernels in `kernels/packed_common.h` are a transcription.

use rayon::prelude::*;

use crate::{phase_params, run_clocks, Dims, Engine, Lattice, PhaseParams};

/// Packed layout: `planes` planes of `nz * ny * (nx / 64)` words, x-word fastest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub dims: Dims,
    pub planes: usize,
}

impl Layout {
    /// Fails if `nx` is not a multiple of 64.
    pub fn new(dims: Dims, planes: usize) -> Result<Self, String> {
        if dims.x % 64 != 0 {
            return Err(format!("packed engines need nx to be a multiple of 64 (got {})", dims.x));
        }
        Ok(Self { dims, planes })
    }
    pub fn nwx(&self) -> usize {
        self.dims.x as usize / 64
    }
    pub fn plane_words(&self) -> usize {
        self.nwx() * self.dims.y as usize * self.dims.z as usize
    }
    pub fn words(&self) -> usize {
        self.plane_words() * self.planes
    }
}

/// Planes needed to hold every state in `l` exactly.
pub fn planes_for(l: &Lattice) -> Result<usize, String> {
    let neg = l.cells.iter().any(|&c| c < 0);
    let max = l.cells.iter().map(|&c| (c as i32).unsigned_abs()).max().unwrap_or(0);
    Ok(match (max, neg) {
        (0 | 1, false) => 1,
        (0 | 1, true) => 2,
        (m, _) => 2 + (32 - (m - 1).leading_zeros()) as usize,
    })
}

pub fn pack(l: &Lattice, layout: Layout) -> Vec<u64> {
    let mut w = vec![0u64; layout.words()];
    let pw = layout.plane_words();
    for (i, &c) in l.cells.iter().enumerate() {
        if c == 0 {
            continue;
        }
        let (word, bit) = (i / 64, i % 64);
        w[word] |= 1 << bit;
        let mag = (c as i32).unsigned_abs() - 1;
        for p in 1..layout.planes {
            let on = if p == 1 { c < 0 } else { (mag >> (p - 2)) & 1 == 1 };
            if on {
                w[p * pw + word] |= 1 << bit;
            }
        }
    }
    w
}

pub fn unpack(w: &[u64], layout: Layout) -> Lattice {
    let mut l = Lattice::new(layout.dims);
    let pw = layout.plane_words();
    for (i, c) in l.cells.iter_mut().enumerate() {
        let (word, bit) = (i / 64, i % 64);
        if (w[word] >> bit) & 1 == 0 {
            continue;
        }
        let neg = layout.planes > 1 && (w[pw + word] >> bit) & 1 == 1;
        let mut mag = 0u32;
        for p in 2..layout.planes {
            mag |= (((w[p * pw + word] >> bit) & 1) as u32) << (p - 2);
        }
        let v = (mag + 1) as i32;
        *c = if neg { -v } else { v } as i8;
    }
    l
}

/// Word whose bit `i` is the cell at x-offset `dx` from bit `i` of word `wx`,
/// given the row's words at `wx - 1`, `wx`, `wx + 1`.
#[inline(always)]
fn shift(row: [u64; 3], dx: i32) -> u64 {
    match dx {
        0 => row[1],
        d if d > 0 => (row[1] >> d) | (row[2] << (64 - d)),
        d => (row[1] << -d) | (row[0] >> (64 + d)),
    }
}

/// One phase from `src` into `dst`.
pub fn apply_phase(src: &[u64], dst: &mut [u64], layout: Layout, p: PhaseParams) {
    let (nwx, ny, nz) = (layout.nwx() as i32, layout.dims.y as i32, layout.dims.z as i32);
    let pw = layout.plane_words();
    let slab = nwx as usize * ny as usize;
    let (u, v) = (p.u, p.v);

    // Split dst into z-slabs per plane so each z can be written in parallel.
    let mut slabs: Vec<Vec<&mut [u64]>> = (0..nz).map(|_| Vec::with_capacity(layout.planes)).collect();
    for plane in dst.chunks_mut(pw) {
        for (z, s) in plane.chunks_mut(slab).enumerate() {
            slabs[z].push(s);
        }
    }

    slabs.into_par_iter().enumerate().for_each(|(z, mut out)| {
        let z = z as i32;
        for y in 0..ny {
            for wx in 0..nwx {
                // Row of plane `pl` at in-plane offset (du, dv), as 3 words around wx.
                let row = |pl: usize, du: i32, dv: i32| -> ([u64; 3], i32) {
                    let mut d = [0i32; 3];
                    d[u as usize] += du;
                    d[v as usize] += dv;
                    let yy = (y + d[1]).rem_euclid(ny);
                    let zz = (z + d[2]).rem_euclid(nz);
                    let base = pl * pw + (zz as usize * ny as usize + yy as usize) * nwx as usize;
                    let at = |k: i32| src[base + (wx + k).rem_euclid(nwx) as usize];
                    ([at(-1), at(0), at(1)], d[0])
                };
                let get = |pl: usize, du: i32, dv: i32| {
                    let (r, dx) = row(pl, du, dv);
                    shift(r, dx)
                };
                let occ = |du, dv| get(0, du, dv);
                // Edge words [PP, PM, MP, MM] of cells at offset (bu, bv).
                let edges = |bu: i32, bv: i32| {
                    let o = |du, dv| occ(bu + du, bv + dv);
                    [
                        o(2, -1) | o(-1, 2),
                        o(2, 1) | o(-1, -2),
                        o(-2, -1) | o(1, 2),
                        o(-2, 1) | o(1, -2),
                    ]
                };
                let single = |e: [u64; 4], k: usize| {
                    e[k] & !(e.iter().enumerate().filter(|&(j, _)| j != k).fold(0, |a, (_, &w)| a | w))
                };
                let e0 = edges(0, 0);
                let passive = if (1 - p.active_parity as i32 + y + z) & 1 == 0 {
                    0x5555_5555_5555_5555u64
                } else {
                    0xaaaa_aaaa_aaaa_aaaa
                };
                // (edge index, partner offset, partner's edge index back to us)
                const DIRS: [(usize, i32, i32, usize); 4] = [(0, 1, 1, 3), (1, 1, -1, 2), (2, -1, 1, 1), (3, -1, -1, 0)];
                let mut s = [0u64; 4];
                for (k, &(e, du, dv, back)) in DIRS.iter().enumerate() {
                    let mine = single(e0, e) & passive;
                    if mine != 0 {
                        s[k] = mine & single(edges(du, dv), back);
                    }
                }
                let any = s[0] | s[1] | s[2] | s[3];
                let wi = y as usize * nwx as usize + wx as usize;
                for (pl, o) in out.iter_mut().enumerate() {
                    let mut w = get(pl, 0, 0) & !any;
                    if any != 0 {
                        for (k, &(_, du, dv, _)) in DIRS.iter().enumerate() {
                            if s[k] != 0 {
                                w |= s[k] & get(pl, du, dv);
                            }
                        }
                    }
                    o[wi] = w;
                }
            }
        }
    });
}

pub struct PackedCpu {
    layout: Layout,
    clock: i32,
    cur: Vec<u64>,
    next: Vec<u64>,
}

impl PackedCpu {
    pub fn new(dims: Dims) -> Result<Self, String> {
        let layout = Layout::new(dims, 1)?;
        Ok(Self { layout, clock: 0, cur: vec![], next: vec![] })
    }
}

impl Engine for PackedCpu {
    fn name(&self) -> String {
        format!("cpu-packed ({} threads, {} planes)", rayon::current_num_threads(), self.layout.planes)
    }
    fn dims(&self) -> Dims {
        self.layout.dims
    }
    fn clock(&self) -> i32 {
        self.clock
    }
    fn upload(&mut self, lattice: &Lattice, clock: i32) {
        self.layout = Layout::new(lattice.dims, planes_for(lattice).expect("states")).unwrap();
        self.cur = pack(lattice, self.layout);
        self.next = vec![0; self.cur.len()];
        self.clock = clock;
    }
    fn download(&mut self) -> Lattice {
        unpack(&self.cur, self.layout)
    }
    fn sample(&mut self) -> crate::Sample {
        crate::Sample::Packed { layout: self.layout, words: self.cur.clone() }
    }
    fn step(&mut self, n: u32, forward: bool) {
        for c in run_clocks(&mut self.clock, n, forward) {
            apply_phase(&self.cur, &mut self.next, self.layout, phase_params(c));
            std::mem::swap(&mut self.cur, &mut self.next);
        }
    }
}
