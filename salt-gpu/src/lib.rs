//! Busy Box / SALT reversible 3D cellular automaton (Fredkin & Miller), as in
//! the Processing PBox sketch (`Rule1`/`Rule2`/`Rule5`), on a dense torus.
//!
//! # The rule as a stencil
//!
//! The Java code walks every cell of the active parity and, for each one, proposes
//! four swaps along knight moves in the phase's plane; a swap runs only when both
//! ends were proposed exactly one (distinct) partner. Worked through, that is:
//!
//! * Only cells of the *passive* parity ever move; active cells are catalysts.
//! * A passive cell `A` has four candidate partners, its in-plane diagonal
//!   neighbours `A + (±1, ±1)`. The edge to `A + d` is proposed when either of two
//!   knight-move cells is occupied:
//!   - `d = (+1,+1)`: `A+(2,-1)` or `A+(-1,2)`
//!   - `d = (-1,-1)`: `A+(-2,1)` or `A+(1,-2)`
//!   - `d = (-1,+1)`: `A+(-2,-1)` or `A+(1,2)`
//!   - `d = (+1,-1)`: `A+(2,1)` or `A+(-1,-2)`
//! * `A` and `D = A + d` swap states when that edge is the only proposed edge of
//!   `A` and of `D`.
//!
//! Each phase is therefore a gather stencil with no atomics, and it can run in
//! place: the cell of a swapping pair with `d.u = +1` (the leader) writes both,
//! and nothing else reads passive states. Each phase is an involution, so time
//! runs backwards by applying the phases in reverse order.
//!
//! Phases (6-cycle): 0 even XY, 1 odd YZ, 2 even XZ, 3 odd XY, 4 even YZ, 5 odd XZ,
//! where even/odd is the parity of the catalyst cells.

pub mod cpu;
pub mod packed;
pub mod points;
pub mod reference;
pub mod seeds;

#[cfg(feature = "cuda")]
pub mod cuda;
#[cfg(target_os = "macos")]
pub mod metal;

pub const PHASES: i32 = 6;

/// Plane axes and catalyst parity of one phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhaseParams {
    /// First in-plane axis (0 = x, 1 = y, 2 = z).
    pub u: u32,
    /// Second in-plane axis.
    pub v: u32,
    /// Parity of `x + y + z` of the catalyst cells; the other parity moves.
    pub active_parity: u32,
}

pub fn phase_params(clock: i32) -> PhaseParams {
    let phase = clock.rem_euclid(PHASES);
    let (u, v) = match phase {
        0 | 3 => (0, 1), // XY
        1 | 4 => (1, 2), // YZ
        _ => (0, 2),     // XZ
    };
    PhaseParams { u, v, active_parity: (phase & 1) as u32 }
}

/// Torus dimensions. Every side must be even (so parity is well defined across
/// the wrap) and at least 8 (the stencil reaches 3 cells out).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dims {
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

impl Dims {
    pub fn cube(n: u32) -> Self {
        Self::new(n, n, n)
    }

    pub fn new(x: u32, y: u32, z: u32) -> Self {
        for s in [x, y, z] {
            assert!(s >= 8 && s % 2 == 0, "each side must be even and >= 8, got {s}");
        }
        Self { x, y, z }
    }

    pub fn len(&self) -> usize {
        self.x as usize * self.y as usize * self.z as usize
    }

    pub fn size(&self, axis: u32) -> u32 {
        [self.x, self.y, self.z][axis as usize]
    }

    #[inline]
    pub fn index(&self, x: u32, y: u32, z: u32) -> usize {
        (z as usize * self.y as usize + y as usize) * self.x as usize + x as usize
    }

    /// Lattice index of a signed coordinate, wrapped onto the torus. The origin
    /// sits at index 0, so Java's `gridSize = n` world (coordinates `-n+1..=n`)
    /// is `Dims::cube(2 * n)` with the same parity everywhere.
    #[inline]
    pub fn wrap_index(&self, x: i32, y: i32, z: i32) -> usize {
        self.index(
            x.rem_euclid(self.x as i32) as u32,
            y.rem_euclid(self.y as i32) as u32,
            z.rem_euclid(self.z as i32) as u32,
        )
    }

    /// Inverse of `wrap_index`, in Java's coordinate range: `-L/2+1 ..= L/2`.
    pub fn coord(&self, index: usize) -> (i32, i32, i32) {
        let x = (index % self.x as usize) as i32;
        let y = (index / self.x as usize % self.y as usize) as i32;
        let z = (index / (self.x as usize * self.y as usize)) as i32;
        let c = |v: i32, n: u32| if v > n as i32 / 2 { v - n as i32 } else { v };
        (c(x, self.x), c(y, self.y), c(z, self.z))
    }
}

/// Host copy of the lattice: one signed state per cell, 0 = empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lattice {
    pub dims: Dims,
    pub cells: Vec<i8>,
}

impl Lattice {
    pub fn new(dims: Dims) -> Self {
        Self { dims, cells: vec![0; dims.len()] }
    }

    pub fn get(&self, x: i32, y: i32, z: i32) -> i8 {
        self.cells[self.dims.wrap_index(x, y, z)]
    }

    /// Java `addCell`: overwrite whatever is there.
    pub fn set(&mut self, x: i32, y: i32, z: i32, state: i8) {
        let i = self.dims.wrap_index(x, y, z);
        self.cells[i] = state;
    }

    pub fn population(&self) -> usize {
        self.cells.iter().filter(|&&s| s != 0).count()
    }

    /// Occupied cells as `(x, y, z, state)` in Java coordinates.
    pub fn occupied(&self) -> Vec<(i32, i32, i32, i8)> {
        self.cells
            .iter()
            .enumerate()
            .filter(|(_, &s)| s != 0)
            .map(|(i, &s)| {
                let (x, y, z) = self.dims.coord(i);
                (x, y, z, s)
            })
            .collect()
    }

    /// FNV-1a over the cells, for cheap cross-backend comparison.
    pub fn checksum(&self) -> u64 {
        let mut h = 0xcbf29ce484222325u64;
        for &c in &self.cells {
            h ^= c as u8 as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }
}

/// A simulation engine holding the lattice (on a device or on the host).
pub trait Engine {
    fn name(&self) -> String;
    fn dims(&self) -> Dims;
    fn clock(&self) -> i32;
    /// Replace the lattice and set the clock.
    fn upload(&mut self, lattice: &Lattice, clock: i32);
    /// Copy the lattice back to the host.
    fn download(&mut self) -> Lattice;
    /// Run `n` phases forwards (`apply phase(clock); clock += 1`) or backwards
    /// (`clock -= 1; apply phase(clock)`), so that forwards `n` then backwards
    /// `n` restores the lattice exactly.
    fn step(&mut self, n: u32, forward: bool);
    /// Block until queued work has finished (for timing).
    fn sync(&mut self) {}
    /// A copy of the current state in the engine's own format, for display.
    /// Packed engines return their words, which is 8x smaller than `download`.
    fn sample(&mut self) -> Sample {
        Sample::Bytes(self.download())
    }
}

/// Snapshot of an engine's state (see `points::extract`).
pub enum Sample {
    Bytes(Lattice),
    Packed { layout: packed::Layout, words: Vec<u64> },
}

/// Engines this build can make, fastest first.
pub fn engine_names() -> Vec<&'static str> {
    let mut v = vec![];
    if cfg!(feature = "cuda") {
        v.extend(["cuda-packed", "cuda"]);
    }
    if cfg!(target_os = "macos") {
        v.extend(["metal-packed", "metal"]);
    }
    v.extend(["cpu-packed", "cpu", "ref"]);
    v
}

pub fn default_engine() -> &'static str {
    engine_names()[0]
}

pub fn make_engine(name: &str, dims: Dims) -> Result<Box<dyn Engine + Send>, String> {
    match name {
        "ref" => Ok(Box::new(reference::Reference::new(dims))),
        "cpu" => Ok(Box::new(cpu::Cpu::new(dims))),
        "cpu-packed" => Ok(Box::new(packed::PackedCpu::new(dims)?)),
        #[cfg(target_os = "macos")]
        "metal" => Ok(Box::new(metal::MetalEngine::new(dims, false)?)),
        #[cfg(target_os = "macos")]
        "metal-packed" => Ok(Box::new(metal::MetalEngine::new(dims, true)?)),
        #[cfg(feature = "cuda")]
        "cuda" => Ok(Box::new(cuda::CudaEngine::new(dims, false)?)),
        #[cfg(feature = "cuda")]
        "cuda-packed" => Ok(Box::new(cuda::CudaEngine::new(dims, true)?)),
        other => Err(format!("engine '{other}' is not available in this build")),
    }
}

/// Clock bookkeeping shared by the engines: the phase clocks for a run of `n`.
pub fn run_clocks(clock: &mut i32, n: u32, forward: bool) -> Vec<i32> {
    (0..n)
        .map(|_| {
            if forward {
                *clock += 1;
                *clock - 1
            } else {
                *clock -= 1;
                *clock
            }
        })
        .collect()
}
