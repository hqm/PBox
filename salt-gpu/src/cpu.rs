//! Dense stencil on the CPU, parallel over z-slabs with rayon. This is the same
//! algorithm as the CUDA and Metal kernels, written for readability.

use rayon::prelude::*;

use crate::{phase_params, run_clocks, Dims, Engine, Lattice, PhaseParams};

/// Edge bits of a passive cell, named by the diagonal step `d = (du, dv)`.
pub const PP: u32 = 1; // (+1, +1)
pub const PM: u32 = 2; // (+1, -1)
pub const MP: u32 = 4; // (-1, +1)
pub const MM: u32 = 8; // (-1, -1)

pub struct Cpu {
    lattice: Lattice,
    clock: i32,
}

impl Cpu {
    pub fn new(dims: Dims) -> Self {
        Self { lattice: Lattice::new(dims), clock: 0 }
    }
}

#[derive(Clone, Copy)]
struct Ptr(*mut i8);
unsafe impl Send for Ptr {}
unsafe impl Sync for Ptr {}

/// One phase, in place.
pub fn apply_phase(lat: &mut Lattice, p: PhaseParams) {
    let d = lat.dims;
    let size = [d.x as i32, d.y as i32, d.z as i32];
    let stride = [1isize, d.x as isize, d.x as isize * d.y as isize];
    let (u, v) = (p.u as usize, p.v as usize);
    let ptr = Ptr(lat.cells.as_mut_ptr());

    (0..d.z as i32).into_par_iter().for_each(|z| {
        let ptr = ptr;
        let s = ptr.0;
        for y in 0..d.y as i32 {
            // First x of the moving parity on this row.
            let x0 = (p.active_parity as i32 + 1 + y + z) & 1;
            for x in (x0..d.x as i32).step_by(2) {
                let c = [x, y, z];
                let base = x as isize * stride[0] + y as isize * stride[1] + z as isize * stride[2];
                // Wrapped offset along an axis.
                let off = |axis: usize, delta: i32| -> isize {
                    let mut t = c[axis] + delta;
                    if t < 0 {
                        t += size[axis];
                    } else if t >= size[axis] {
                        t -= size[axis];
                    }
                    (t - c[axis]) as isize * stride[axis]
                };
                let occ = |du: i32, dv: i32| unsafe { *s.offset(base + off(u, du) + off(v, dv)) != 0 };
                let mask = |bu: i32, bv: i32| -> u32 {
                    let o = |du, dv| occ(bu + du, bv + dv);
                    (PP * (o(2, -1) | o(-1, 2)) as u32)
                        | (PM * (o(2, 1) | o(-1, -2)) as u32)
                        | (MP * (o(-2, -1) | o(1, 2)) as u32)
                        | (MM * (o(-2, 1) | o(1, -2)) as u32)
                };
                let m = mask(0, 0);
                // Leader of a pair is the end with du = +1.
                let (dv, partner_mask) = match m {
                    PP => (1, MM),
                    PM => (-1, MP),
                    _ => continue,
                };
                if mask(1, dv) != partner_mask {
                    continue;
                }
                // No other thread touches A or D this phase (see lib.rs).
                unsafe {
                    let a = s.offset(base);
                    let dd = s.offset(base + off(u, 1) + off(v, dv));
                    std::ptr::swap(a, dd);
                }
            }
        }
    });
}

impl Engine for Cpu {
    fn name(&self) -> String {
        format!("cpu ({} threads)", rayon::current_num_threads())
    }
    fn dims(&self) -> Dims {
        self.lattice.dims
    }
    fn clock(&self) -> i32 {
        self.clock
    }
    fn upload(&mut self, lattice: &Lattice, clock: i32) {
        self.lattice = lattice.clone();
        self.clock = clock;
    }
    fn download(&mut self) -> Lattice {
        self.lattice.clone()
    }
    fn step(&mut self, n: u32, forward: bool) {
        for c in run_clocks(&mut self.clock, n, forward) {
            apply_phase(&mut self.lattice, phase_params(c));
        }
    }
}
