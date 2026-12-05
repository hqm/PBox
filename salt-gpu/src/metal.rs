//! Metal engines (Apple GPUs): `metal` (one byte per cell, in place) and
//! `metal-packed` (64 cells per word, double buffered). Buffers use shared
//! storage, so upload and download are memcpys over unified memory.

use metal::{Buffer, CommandQueue, ComputePipelineState, Device, MTLResourceOptions, MTLSize};

use crate::packed::{pack, planes_for, unpack, Layout};
use crate::{phase_params, run_clocks, Dims, Engine, Lattice, PhaseParams};

/// Phases encoded per command buffer.
const BATCH: usize = 4096;

enum Store {
    Bytes(Buffer),
    /// Current and next buffers; `cur` indexes the live one.
    Packed { layout: Layout, bufs: [Buffer; 2], cur: usize },
}

pub struct MetalEngine {
    dims: Dims,
    clock: i32,
    device: Device,
    queue: CommandQueue,
    /// Pipelines for the XY, YZ and XZ planes.
    pipes: [ComputePipelineState; 3],
    store: Store,
}

pub fn source() -> String {
    include_str!("kernels/salt.metal")
        .replace("//@COMMON@", include_str!("kernels/salt_common.h"))
        .replace("//@PACKED@", include_str!("kernels/packed_common.h"))
}

fn plane_index(p: PhaseParams) -> usize {
    match (p.u, p.v) {
        (0, 1) => 0,
        (1, 2) => 1,
        _ => 2,
    }
}

impl MetalEngine {
    pub fn new(dims: Dims, packed: bool) -> Result<Self, String> {
        let device = Device::system_default().ok_or("no Metal device")?;
        let opts = metal::CompileOptions::new();
        opts.set_fast_math_enabled(true);
        let lib = device.new_library_with_source(&source(), &opts)?;
        let pipe = |name: &str| -> Result<ComputePipelineState, String> {
            let f = lib.get_function(name, None)?;
            device.new_compute_pipeline_state_with_function(&f)
        };
        let shared = MTLResourceOptions::StorageModeShared;
        let (pipes, store) = if packed {
            let layout = Layout::new(dims, 1)?;
            let bufs = [device.new_buffer(8, shared), device.new_buffer(8, shared)];
            ([pipe("packed_xy")?, pipe("packed_yz")?, pipe("packed_xz")?], Store::Packed { layout, bufs, cur: 0 })
        } else {
            if dims.len() >= 1 << 31 {
                return Err("byte engine is limited to 2^31 cells; use metal-packed".into());
            }
            let buf = device.new_buffer(dims.len() as u64, shared);
            ([pipe("salt_xy")?, pipe("salt_yz")?, pipe("salt_xz")?], Store::Bytes(buf))
        };
        let queue = device.new_command_queue();
        Ok(Self { dims, clock: 0, device, queue, pipes, store })
    }

    fn run(&mut self, clocks: &[i32]) {
        let d = self.dims;
        for chunk in clocks.chunks(BATCH) {
            objc::rc::autoreleasepool(|| {
                let cb = self.queue.new_command_buffer();
                let enc = cb.new_compute_command_encoder();
                for &c in chunk {
                    let p = phase_params(c);
                    let pipe = &self.pipes[plane_index(p)];
                    enc.set_compute_pipeline_state(pipe);
                    let w = pipe.thread_execution_width();
                    match &mut self.store {
                        Store::Bytes(buf) => {
                            let grid = MTLSize::new(d.x as u64 / 2, d.y as u64, d.z as u64);
                            enc.set_buffer(0, Some(buf), 0);
                            let params = [d.x as i32, d.y as i32, d.z as i32, p.active_parity as i32];
                            enc.set_bytes(1, 16, params.as_ptr() as *const _);
                            let h = (pipe.max_total_threads_per_threadgroup() / w).min(4);
                            enc.dispatch_threads(grid, MTLSize::new(w.min(grid.width), h, 1));
                        }
                        Store::Packed { layout, bufs, cur } => {
                            enc.set_buffer(0, Some(&bufs[*cur]), 0);
                            enc.set_buffer(1, Some(&bufs[1 - *cur]), 0);
                            let params = [layout.nwx() as i32, d.y as i32, d.z as i32, p.active_parity as i32, layout.planes as i32];
                            enc.set_bytes(2, 20, params.as_ptr() as *const _);
                            let n = layout.plane_words() as u64;
                            enc.dispatch_threads(MTLSize::new(n, 1, 1), MTLSize::new(w * 4, 1, 1));
                            *cur = 1 - *cur;
                        }
                    }
                }
                enc.end_encoding();
                cb.commit();
                cb.wait_until_completed();
            });
        }
    }
}

fn slice<T>(b: &Buffer, n: usize) -> &mut [T] {
    unsafe { std::slice::from_raw_parts_mut(b.contents() as *mut T, n) }
}

impl Engine for MetalEngine {
    fn name(&self) -> String {
        match &self.store {
            Store::Bytes(_) => format!("metal ({})", self.device.name()),
            Store::Packed { layout, .. } => format!("metal-packed ({}, {} planes)", self.device.name(), layout.planes),
        }
    }
    fn dims(&self) -> Dims {
        self.dims
    }
    fn clock(&self) -> i32 {
        self.clock
    }
    fn upload(&mut self, lattice: &Lattice, clock: i32) {
        assert_eq!(lattice.dims, self.dims);
        match &mut self.store {
            Store::Bytes(buf) => slice(buf, lattice.cells.len()).copy_from_slice(&lattice.cells),
            Store::Packed { layout, bufs, cur } => {
                *layout = Layout::new(self.dims, planes_for(lattice).expect("states")).unwrap();
                let words = pack(lattice, *layout);
                let bytes = (words.len() * 8) as u64;
                let shared = MTLResourceOptions::StorageModeShared;
                *bufs = [self.device.new_buffer(bytes, shared), self.device.new_buffer(bytes, shared)];
                *cur = 0;
                slice(&bufs[0], words.len()).copy_from_slice(&words);
            }
        }
        self.clock = clock;
    }
    fn download(&mut self) -> Lattice {
        match &self.store {
            Store::Bytes(buf) => Lattice { dims: self.dims, cells: slice::<i8>(buf, self.dims.len()).to_vec() },
            Store::Packed { layout, bufs, cur } => unpack(slice(&bufs[*cur], layout.words()), *layout),
        }
    }
    fn sample(&mut self) -> crate::Sample {
        match &self.store {
            Store::Bytes(_) => crate::Sample::Bytes(self.download()),
            Store::Packed { layout, bufs, cur } => {
                crate::Sample::Packed { layout: *layout, words: slice::<u64>(&bufs[*cur], layout.words()).to_vec() }
            }
        }
    }
    fn step(&mut self, n: u32, forward: bool) {
        let clocks = run_clocks(&mut self.clock, n, forward);
        self.run(&clocks);
    }
}
