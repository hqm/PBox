//! Line-for-line port of the Java algorithm (`Rule2.busybox`, `proposeSwap`,
//! `doSwaps`, `swapCells`): sparse cells, a proposal map with de-duplicated
//! partner lists, and swap modes. Slow; it exists to check the stencil engines.

use std::collections::HashMap;

use crate::{phase_params, run_clocks, Dims, Engine, Lattice};

type C = (i32, i32, i32);

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    CanSwap,
    Swapped,
}

struct Cell {
    state: i8,
    mode: Mode,
    even: bool,
}

pub struct Reference {
    n: i32,
    dims: Dims,
    clock: i32,
    /// Location -> cell id; cells keep their identity when they move, as in Java.
    grid: HashMap<C, usize>,
    cells: Vec<Cell>,
}

/// Java `Coord.wrap(n)` (Java `%` truncates toward zero, as Rust's does).
fn wrap1(mut v: i32, n: i32) -> i32 {
    if v > n {
        v = v % n - n;
    }
    if v < -n + 1 {
        v = v % n + n;
    }
    v
}

impl Reference {
    /// `dims` must be a cube of side `2 * gridSize`.
    pub fn new(dims: Dims) -> Self {
        assert!(dims.x == dims.y && dims.y == dims.z, "reference engine needs a cube");
        Self { n: dims.x as i32 / 2, dims, clock: 0, grid: HashMap::new(), cells: Vec::new() }
    }

    fn wrap(&self, c: C) -> C {
        (wrap1(c.0, self.n), wrap1(c.1, self.n), wrap1(c.2, self.n))
    }

    fn apply_phase(&mut self, clock: i32) {
        let p = phase_params(clock);
        let at = |du: i32, dv: i32| {
            let mut d = [0; 3];
            d[p.u as usize] = du;
            d[p.v as usize] = dv;
            (d[0], d[1], d[2])
        };
        // (s1.a, s1.b), (s2.a, s2.b) in the phase's plane.
        let pairs = [(at(2, 1), at(1, 2)), (at(2, -1), at(1, -2))];
        let want_even = p.active_parity == 0;

        let mut swaps: HashMap<C, Vec<C>> = HashMap::new();
        let mut propose = |a: C, b: C, me: &Self| {
            let (a, b) = (me.wrap(a), me.wrap(b));
            let la = swaps.entry(a).or_default();
            if !la.contains(&b) {
                la.push(b);
            }
            let lb = swaps.entry(b).or_default();
            if !lb.contains(&a) {
                lb.push(a);
            }
        };
        let add = |a: C, b: C| (a.0 + b.0, a.1 + b.1, a.2 + b.2);
        let sub = |a: C, b: C| (a.0 - b.0, a.1 - b.1, a.2 - b.2);

        let centers: Vec<C> = self
            .grid
            .iter()
            .filter(|(_, &id)| self.cells[id].even == want_even && self.cells[id].state != 0)
            .map(|(&c, _)| c)
            .collect();
        for c in centers {
            for &(a, b) in &pairs {
                propose(add(c, a), add(c, b), self);
            }
            for &(a, b) in &pairs {
                propose(sub(c, a), sub(c, b), self);
            }
        }

        for cell in &mut self.cells {
            cell.mode = Mode::CanSwap;
        }
        // Java iterates a HashMap, so order is arbitrary; the modes make it not matter.
        for (loc_a, swaps_a) in &swaps {
            if swaps_a.len() > 1 {
                continue;
            }
            let loc_b = swaps_a[0];
            let swaps_b = &swaps[&loc_b];
            if swaps_b.len() > 1 || swaps_b[0] != *loc_a {
                continue;
            }
            self.swap_cells(*loc_a, loc_b);
        }
    }

    fn swap_cells(&mut self, la: C, lb: C) {
        let a = self.grid.get(&la).copied();
        let b = self.grid.get(&lb).copied();
        let can = |id: Option<usize>, me: &Self| id.is_some_and(|i| me.cells[i].mode == Mode::CanSwap);
        if can(a, self) && can(b, self) {
            let (a, b) = (a.unwrap(), b.unwrap());
            let t = self.cells[a].state;
            self.cells[a].state = self.cells[b].state;
            self.cells[b].state = t;
            self.cells[a].mode = Mode::Swapped;
            self.cells[b].mode = Mode::Swapped;
        } else if can(a, self) {
            self.move_cell(a.unwrap(), la, lb);
        } else if can(b, self) {
            self.move_cell(b.unwrap(), lb, la);
        }
    }

    fn move_cell(&mut self, id: usize, from: C, to: C) {
        self.grid.remove(&from);
        self.grid.insert(to, id);
        self.cells[id].mode = Mode::Swapped;
    }
}

impl Engine for Reference {
    fn name(&self) -> String {
        "reference (Java port)".into()
    }
    fn dims(&self) -> Dims {
        self.dims
    }
    fn clock(&self) -> i32 {
        self.clock
    }
    fn upload(&mut self, lattice: &Lattice, clock: i32) {
        assert_eq!(lattice.dims, self.dims);
        self.grid.clear();
        self.cells.clear();
        for (x, y, z, s) in lattice.occupied() {
            let id = self.cells.len();
            self.cells.push(Cell { state: s, mode: Mode::CanSwap, even: (x + y + z) % 2 == 0 });
            self.grid.insert((x, y, z), id);
        }
        self.clock = clock;
    }
    fn download(&mut self) -> Lattice {
        let mut l = Lattice::new(self.dims);
        for (&(x, y, z), &id) in &self.grid {
            l.set(x, y, z, self.cells[id].state);
        }
        l
    }
    fn step(&mut self, n: u32, forward: bool) {
        for c in run_clocks(&mut self.clock, n, forward) {
            self.apply_phase(c);
        }
    }
}
