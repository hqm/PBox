# salt-gpu

The Busy Box / SALT reversible 3D cellular automaton (Fredkin & Miller), ported
from the Processing [PBox](../) sketch (`Rule1`, `Rule2` and `Rule5`, which share
one rule) to Rust, with CUDA and Metal kernels.

## Engines

| engine | where | storage | notes |
|---|---|---|---|
| `ref` | any | sparse hash map | line-for-line port of the Java `proposeSwap`/`doSwaps`; slow, used to check the others |
| `cpu` | any | 1 byte per cell | rayon, in place |
| `cpu-packed` | any | 64 cells per `u64` | rayon |
| `metal` | macOS | 1 byte per cell | in place |
| `metal-packed` | macOS | 64 cells per `u64` | default GPU engine on a Mac |
| `cuda` | NVIDIA, `--features cuda` | 1 byte per cell | in place, NVRTC |
| `cuda-packed` | NVIDIA, `--features cuda` | 64 cells per `u64` | default GPU engine with CUDA |

Packed engines keep states exactly: plane 0 is occupancy, plane 1 the sign and
planes 2+ the bits of `|state| - 1`. A seed of only `+1` cells needs one plane;
`±1` seeds need two.

All engines produce identical lattices phase by phase (checked against `ref`),
and running backwards restores the seed exactly.

## Speed

Random gas at 8% density, cell updates per second (cells × phases / time):

| engine | 512³ | 1024³ | 2048³ |
|---|---|---|---|
| `cpu` (Apple M3, 8 threads) | 1.05 G | | |
| `metal` (Apple M3) | 9.6 G | | |
| `metal-packed` (Apple M3) | 152 G (0.88 ms/phase) | 166 G | |
| CUDA byte kernel (RTX 5090) | 314 G (0.43 ms/phase) | | |
| CUDA packed kernel (RTX 5090) | 5.1 T (26 µs/phase) | 4.8 T | 4.7 T (1.8 ms/phase) |

The RTX 5090 numbers come from `tests/cuda_harness.cu`, which runs the same
kernel source without Rust (see below).

## Viewer

```bash
cargo run --release --bin salt-view                     # Rule5 seed, 256³, fastest engine
cargo run --release --bin salt-view -- --seed random --density 0.08 --size 512 --run
```

The engine runs on its own thread, flat out by default or at a set number of
phases per second. The window samples the state at a set rate (default 30 per
second) and skips everything in between, so display speed never slows the GPU.
A second thread turns each sample into a point list. If it is still busy when
the next sample is due, that sample is dropped. Above the point budget (default
2M), every k-th cell is drawn, so the view stays evenly sampled.

Cells are drawn as shaded sphere sprites in the Java sketch's colours (parity
and state). Space runs or pauses, N steps one phase, C one 6-phase cycle, T
reverses time, R resets with the setup in the side panel, and P saves the window
as `salt-<clock>.png`. Drag to orbit, right-drag to pan, scroll to zoom.
`--shot FILE.png --shot-after SECONDS` saves one image and quits.

Trails work like the Java sketch's `trails` setting (key L, or `--trail
cells|com`): off, a cyan crumb at every cell, or a green crumb at the centre of
mass (a plain mean, as in the original). Crumbs go into a ring buffer of a set
number of points (`--trail-points`, default 200,000) and darken with age. They
are taken once per sample, so a fast run leaves gaps between crumbs. "crumb
every phase" (`--every-phase`) samples after every phase and never skips one,
like the original, which caps the simulation to the sampling speed (about 2,000
phases/s for Rule5 at 256³). `--speed` limits phases per second, for example
`--seed rule2 --trail com --every-phase --speed 2000`.

On an M3, Rule5 at 256³ runs at about 17.5k phases/s while showing 30
samples/s. A 512³ gas at 8% density (10.7M cells) runs at about 950 phases/s and
draws 1.8M points per sample.

## How the rule becomes a stencil

The Java code walks the cells of the active parity and proposes four knight-move
swaps around each one. A swap runs only when each end was proposed exactly one
partner. Worked through:

- Only the other (passive) parity moves. Active cells act as catalysts.
- A passive cell `A` can only swap with one of its 4 diagonal neighbours in the
  plane, `A + (±1, ±1)`. The edge to `A + d` is proposed if either of 2 cells is
  occupied (`d = (+1,+1)`: `A+(2,-1)` or `A+(-1,2)`, and so on; see `src/lib.rs`).
- `A` and `A + d` swap when that edge is the only proposed edge for both of them.

So a phase is a gather stencil with no hash maps and no atomics. The byte
kernels run in place: the `+u` end of each pair writes both cells. The packed
kernels evaluate the same logic 64 cells at a time with shifts, ANDs and ORs.
Each phase is its own inverse, so time runs backwards by applying the phases
in reverse order.

The lattice is a torus whose sides must be even and at least 8. Packed engines
also need `nx` to be a multiple of 64. Java's `gridSize = 100` world
(coordinates `-99..=100`) is `--size 200`.

## Use

```bash
cargo build --release                      # Mac: cpu + metal engines, salt + salt-view
cargo build --release --features cuda      # Linux + CUDA toolkit (nvcc on PATH)
cargo build --release --no-default-features --features cuda   # headless GPU box: no viewer
```

```bash
./target/release/salt verify --size 64 --steps 120               # all engines vs the Java port
./target/release/salt bench --size 512 --steps 600               # default GPU engine
./target/release/salt bench --engine metal --size 256
./target/release/salt run --seed rule2 --size 200 --steps 600 --dump cells.csv
```

Seeds: `rule1`, `rule2`, `rule5`, `lattice` (the base `Rule.initConfig`),
`random` and `random2` (`±1`), with `--density` and `--rng`. Use `--nx/--ny/--nz`
for a non-cubic grid.

```bash
cargo test --release      # every available engine, phase by phase, vs the reference
```

### Checking the CUDA kernels without Rust

`tests/cuda_harness.cu` `#include`s the kernel source and runs it on a raw lattice:

```bash
nvcc -O3 -arch=native -I src/kernels tests/cuda_harness.cu -o salt_harness
./salt_harness seed.bin 512 512 512 600 packed     # seed from: salt run --steps 0 --save seed.bin
./salt_harness random:0.08 1024 1024 1024 600 packed
```

It prints the same FNV checksum that `salt run` / `salt bench` print.

## Layout

- `src/lib.rs`: dims, lattice, phase schedule, `Engine` trait, rule derivation
- `src/reference.rs`: Java port
- `src/cpu.rs`, `src/packed.rs`: CPU engines and the packed format
- `src/kernels/salt_common.h`, `src/kernels/packed_common.h`: the stencils, shared by both GPUs
- `src/kernels/salt.cu`, `src/kernels/salt.metal`: thin per-API wrappers
- `src/cuda.rs`, `src/metal.rs`: engines
- `src/seeds.rs`: starting configurations from the Java rules
- `src/points.rs`: sampled state to a display point list
- `src/bin/salt-view/`: the viewer (`sim.rs` engine thread, `render.rs` OpenGL points, `trail.rs` trails, `main.rs` UI)

## Not ported

`Rule3` (unfinished in the Java) and `Rule4` (the 12-phase shuttle rule) are not
ported. Cell editing with a cursor, from the Java sketch, is not in `salt-view`.
The older `../pbox-rs` viewer has it, but steps on the CPU.
