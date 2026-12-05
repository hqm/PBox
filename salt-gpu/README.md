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
cargo build --release                      # Mac: cpu + metal engines
cargo build --release --features cuda      # Linux + CUDA toolkit (nvcc on PATH)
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

## Not ported

`Rule3` (unfinished in the Java) and `Rule4` (the 12-phase shuttle rule) are not
ported. The interactive viewer stays in `../pbox-rs`, which still steps on the CPU.
