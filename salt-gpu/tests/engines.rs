//! Every engine must match the Java-port reference phase by phase, and must
//! restore the seed when run backwards.

use salt_gpu::{cpu::Cpu, packed::PackedCpu, reference::Reference, seeds, Dims, Engine, Lattice};

fn engines(dims: Dims) -> Vec<Box<dyn Engine>> {
    let mut v: Vec<Box<dyn Engine>> = vec![Box::new(Cpu::new(dims)), Box::new(PackedCpu::new(dims).unwrap())];
    #[cfg(target_os = "macos")]
    {
        v.push(Box::new(salt_gpu::metal::MetalEngine::new(dims, false).unwrap()));
        v.push(Box::new(salt_gpu::metal::MetalEngine::new(dims, true).unwrap()));
    }
    #[cfg(feature = "cuda")]
    {
        v.push(Box::new(salt_gpu::cuda::CudaEngine::new(dims, false).unwrap()));
        v.push(Box::new(salt_gpu::cuda::CudaEngine::new(dims, true).unwrap()));
    }
    v
}

fn check(seed: Lattice, phases: u32) {
    let dims = seed.dims;
    let mut reference = Reference::new(dims);
    reference.upload(&seed, 0);
    let mut es = engines(dims);
    for e in es.iter_mut() {
        e.upload(&seed, 0);
    }
    for t in 1..=phases {
        reference.step(1, true);
        let want = reference.download();
        for e in es.iter_mut() {
            e.step(1, true);
            assert!(e.download() == want, "{} differs from the reference after {t} phases", e.name());
        }
    }
    for e in es.iter_mut() {
        e.step(phases, false);
        assert!(e.download() == seed && e.clock() == 0, "{} did not run back to the seed", e.name());
    }
}

#[test]
fn random_gas() {
    check(seeds::random(Dims::cube(64), 0.1, false, 11), 60);
}

#[test]
fn dense_signed_gas() {
    check(seeds::random(Dims::cube(64), 0.35, true, 12), 36);
}

#[test]
fn rule2_seed() {
    check(seeds::rule2(Dims::cube(64)), 240);
}

#[test]
fn multi_valued_states() {
    // States beyond ±1 exercise the packed engines' extra planes.
    let mut l = seeds::random(Dims::cube(64), 0.2, true, 13);
    for (i, c) in l.cells.iter_mut().enumerate() {
        if *c != 0 && i % 3 == 0 {
            *c *= 1 + (i % 5) as i8;
        }
    }
    check(l, 36);
}

#[test]
fn non_cubic_grid() {
    // The reference needs a cube, so compare against the byte CPU engine.
    let seed = seeds::random(Dims::new(128, 24, 40), 0.15, false, 14);
    let mut base = Cpu::new(seed.dims);
    base.upload(&seed, 0);
    base.step(300, true);
    let want = base.download();
    for mut e in engines(seed.dims) {
        e.upload(&seed, 0);
        e.step(300, true);
        assert!(e.download() == want, "{} differs on a 128x24x40 grid", e.name());
    }
}
