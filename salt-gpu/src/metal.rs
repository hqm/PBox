//! Metal engines (Apple GPUs): `metal` (one byte per cell, in place) and
//! `metal-packed` (64 cells per word, double buffered). Buffers use shared
//! storage, so upload and download are memcpys over unified memory.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_foundation::NSString;
use objc2_metal::{
    MTLBuffer, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLCompileOptions, MTLComputeCommandEncoder,
    MTLComputePipelineState, MTLCreateSystemDefaultDevice, MTLDevice, MTLLibrary, MTLMathMode, MTLResourceOptions,
    MTLSize,
};

use crate::packed::{pack, planes_for, unpack, Layout};
use crate::{phase_params, run_clocks, Dims, Engine, Lattice, PhaseParams};

// MTLCreateSystemDefaultDevice returns no device unless CoreGraphics is linked.
#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {}

/// Phases encoded per command buffer.
const BATCH: usize = 4096;

type Device = Retained<ProtocolObject<dyn MTLDevice>>;
type Buffer = Retained<ProtocolObject<dyn MTLBuffer>>;
type Queue = Retained<ProtocolObject<dyn MTLCommandQueue>>;
type Pipeline = Retained<ProtocolObject<dyn MTLComputePipelineState>>;

enum Store {
    Bytes(Buffer),
    /// Current and next buffers; `cur` indexes the live one.
    Packed { layout: Layout, bufs: [Buffer; 2], cur: usize },
}

pub struct MetalEngine {
    dims: Dims,
    clock: i32,
    device: Device,
    queue: Queue,
    /// Pipelines for the XY, YZ and XZ planes.
    pipes: [Pipeline; 3],
    store: Store,
}

// Metal devices, queues, pipeline states and buffers are thread-safe (Apple's
// Metal guide, "Multithreading"); the engine moves to the viewer's sim thread
// and is only ever used by one thread at a time.
unsafe impl Send for MetalEngine {}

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

fn new_buffer(device: &Device, bytes: usize) -> Buffer {
    device
        .newBufferWithLength_options(bytes.max(8), MTLResourceOptions::StorageModeShared)
        .unwrap_or_else(|| panic!("could not allocate a {bytes}-byte Metal buffer"))
}

fn size(width: usize, height: usize, depth: usize) -> MTLSize {
    MTLSize { width, height, depth }
}

impl MetalEngine {
    pub fn new(dims: Dims, packed: bool) -> Result<Self, String> {
        let device = MTLCreateSystemDefaultDevice().ok_or("no Metal device")?;
        let opts = MTLCompileOptions::new();
        opts.setMathMode(MTLMathMode::Fast);
        let lib = device
            .newLibraryWithSource_options_error(&NSString::from_str(&source()), Some(&opts))
            .map_err(|e| e.localizedDescription().to_string())?;
        let pipe = |name: &str| -> Result<Pipeline, String> {
            let f = lib.newFunctionWithName(&NSString::from_str(name)).ok_or(format!("no kernel {name}"))?;
            device.newComputePipelineStateWithFunction_error(&f).map_err(|e| e.localizedDescription().to_string())
        };
        let (pipes, store) = if packed {
            let layout = Layout::new(dims, 1)?;
            let bufs = [new_buffer(&device, 8), new_buffer(&device, 8)];
            ([pipe("packed_xy")?, pipe("packed_yz")?, pipe("packed_xz")?], Store::Packed { layout, bufs, cur: 0 })
        } else {
            if dims.len() >= 1 << 31 {
                return Err("byte engine is limited to 2^31 cells; use metal-packed".into());
            }
            let buf = new_buffer(&device, dims.len());
            ([pipe("salt_xy")?, pipe("salt_yz")?, pipe("salt_xz")?], Store::Bytes(buf))
        };
        let queue = device.newCommandQueue().ok_or("no Metal command queue")?;
        Ok(Self { dims, clock: 0, device, queue, pipes, store })
    }

    fn run(&mut self, clocks: &[i32]) {
        let d = self.dims;
        for chunk in clocks.chunks(BATCH) {
            autoreleasepool(|_| {
                let cb = self.queue.commandBuffer().expect("command buffer");
                let enc = cb.computeCommandEncoder().expect("compute encoder");
                for &c in chunk {
                    let p = phase_params(c);
                    let pipe = &self.pipes[plane_index(p)];
                    enc.setComputePipelineState(pipe);
                    let w = pipe.threadExecutionWidth();
                    // SAFETY: buffer indices and parameter sizes match the kernel
                    // signatures in kernels/salt.metal, and the grids cover exactly
                    // the cells (or words) the kernels bounds-check against.
                    unsafe {
                        match &mut self.store {
                            Store::Bytes(buf) => {
                                let grid = size(d.x as usize / 2, d.y as usize, d.z as usize);
                                enc.setBuffer_offset_atIndex(Some(buf), 0, 0);
                                let params = [d.x as i32, d.y as i32, d.z as i32, p.active_parity as i32];
                                enc.setBytes_length_atIndex(NonNull::from(&params).cast::<c_void>(), 16, 1);
                                let h = (pipe.maxTotalThreadsPerThreadgroup() / w).min(4);
                                enc.dispatchThreads_threadsPerThreadgroup(grid, size(w.min(grid.width), h, 1));
                            }
                            Store::Packed { layout, bufs, cur } => {
                                enc.setBuffer_offset_atIndex(Some(&bufs[*cur]), 0, 0);
                                enc.setBuffer_offset_atIndex(Some(&bufs[1 - *cur]), 0, 1);
                                let params = [layout.nwx() as i32, d.y as i32, d.z as i32, p.active_parity as i32, layout.planes as i32];
                                enc.setBytes_length_atIndex(NonNull::from(&params).cast::<c_void>(), 20, 2);
                                enc.dispatchThreads_threadsPerThreadgroup(size(layout.plane_words(), 1, 1), size(w * 4, 1, 1));
                                *cur = 1 - *cur;
                            }
                        }
                    }
                }
                enc.endEncoding();
                cb.commit();
                cb.waitUntilCompleted();
            });
        }
    }
}

fn slice<T>(b: &Buffer, n: usize) -> &mut [T] {
    unsafe { std::slice::from_raw_parts_mut(b.contents().as_ptr() as *mut T, n) }
}

impl Engine for MetalEngine {
    fn name(&self) -> String {
        let gpu = self.device.name();
        match &self.store {
            Store::Bytes(_) => format!("metal ({gpu})"),
            Store::Packed { layout, .. } => format!("metal-packed ({gpu}, {} planes)", layout.planes),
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
                *bufs = [new_buffer(&self.device, words.len() * 8), new_buffer(&self.device, words.len() * 8)];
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
