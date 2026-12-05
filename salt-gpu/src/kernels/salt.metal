#include <metal_stdlib>
using namespace metal;

#define GLOBAL device
#define DEVFN inline
#define THREAD thread
#define U64 ulong

// salt_common.h and packed_common.h are pasted here by metal.rs.
//@COMMON@
//@PACKED@

// p = (nx, ny, nz, active parity); grid = (nx / 2, ny, nz).
#define SALT_KERNEL(name, U, V)                                                      \
    kernel void name(device signed char* s [[buffer(0)]], constant int4& p [[buffer(1)]], \
                     uint3 g [[thread_position_in_grid]]) {                             \
        salt_cell<U, V>(s, p.x, p.y, p.z, p.w, (int)g.x, (int)g.y, (int)g.z);         \
    }

SALT_KERNEL(salt_xy, 0, 1)
SALT_KERNEL(salt_yz, 1, 2)
SALT_KERNEL(salt_xz, 0, 2)

// Packed kernels: p = (nwx, ny, nz, act, planes); grid = planes' word count.
struct SaltPackedParams { int nwx, ny, nz, act, planes; };
#define SALT_PACKED_KERNEL(name, U, V)                                                         \
    kernel void name(const device ulong* src [[buffer(0)]], device ulong* dst [[buffer(1)]],   \
                     constant SaltPackedParams& p [[buffer(2)]], uint i [[thread_position_in_grid]]) { \
        salt_packed_word<U, V>(src, dst, p.nwx, p.ny, p.nz, p.act, p.planes, i);                 \
    }

SALT_PACKED_KERNEL(packed_xy, 0, 1)
SALT_PACKED_KERNEL(packed_yz, 1, 2)
SALT_PACKED_KERNEL(packed_xz, 0, 2)
