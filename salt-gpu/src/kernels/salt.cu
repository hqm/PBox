// CUDA wrappers around salt_common.h (pasted in by cuda.rs, or #included by
// the nvcc test harness).

#define GLOBAL
#define DEVFN __device__ __forceinline__
#define THREAD
#define U64 unsigned long long

#ifndef SALT_NO_COMMON_INCLUDE
#include "salt_common.h"
#include "packed_common.h"
#endif
//@COMMON@
//@PACKED@

// grid = (ceil(nx / 2 / bx), ceil(ny / by), nz); one thread per moving cell.
#define SALT_KERNEL(name, U, V)                                                                \
    extern "C" __global__ void name(signed char* __restrict__ s, int nx, int ny, int nz, int act) { \
        int tx = blockIdx.x * blockDim.x + threadIdx.x;                                        \
        int y = blockIdx.y * blockDim.y + threadIdx.y;                                         \
        int z = blockIdx.z;                                                                    \
        if (tx < nx / 2) salt_cell<U, V>(s, nx, ny, nz, act, tx, y, z);                        \
    }

SALT_KERNEL(salt_xy, 0, 1)
SALT_KERNEL(salt_yz, 1, 2)
SALT_KERNEL(salt_xz, 0, 2)

// Packed kernels: one thread per word, 1-D grid over one plane's words.
#define SALT_PACKED_KERNEL(name, U, V)                                                              \
    extern "C" __global__ void name(const U64* __restrict__ src, U64* __restrict__ dst, int nwx, int ny, \
                                    int nz, int act, int planes) {                                  \
        salt_packed_word<U, V>(src, dst, nwx, ny, nz, act, planes, blockIdx.x * blockDim.x + threadIdx.x); \
    }

SALT_PACKED_KERNEL(packed_xy, 0, 1)
SALT_PACKED_KERNEL(packed_yz, 1, 2)
SALT_PACKED_KERNEL(packed_xz, 0, 2)
