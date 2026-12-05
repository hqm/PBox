// Busy Box / SALT phase stencil, shared by the CUDA and Metal kernels.
// The including file defines GLOBAL (pointer address space) and DEVFN
// (device-function qualifiers). See lib.rs for the derivation.
//
// One thread per moving (passive-parity) cell: tx indexes the moving cells of
// row (y, z). U and V are the phase's plane axes (0 = x, 1 = y, 2 = z), and act
// is the parity of the catalyst cells.

#define SALT_PP 1  // edge to (+1, +1)
#define SALT_PM 2  // edge to (+1, -1)
#define SALT_MP 4  // edge to (-1, +1)
#define SALT_MM 8  // edge to (-1, -1)

template <int U, int V>
DEVFN void salt_cell(GLOBAL signed char* s, int nx, int ny, int nz, int act, int tx, int y, int z) {
    int x = 2 * tx + ((act + 1 + y + z) & 1);
    if (x >= nx || y >= ny || z >= nz) return;

    const int c[3] = {x, y, z};
    const int n[3] = {nx, ny, nz};
    const int st[3] = {1, nx, nx * ny};
    const int cu = c[U], cv = c[V], nu = n[U], nv = n[V], su = st[U], sv = st[V];
    const unsigned base = (unsigned)x + (unsigned)nx * ((unsigned)y + (unsigned)ny * (unsigned)z);

    // Wrapped offsets: ou[k] for du = k - 2 (du in -2..3), ov[k] for dv = k - 3 (dv in -3..3).
    int ou[6], ov[7];
    for (int k = 0; k < 6; k++) {
        int t = cu + k - 2;
        t += (t < 0) ? nu : 0;
        t -= (t >= nu) ? nu : 0;
        ou[k] = (t - cu) * su;
    }
    for (int k = 0; k < 7; k++) {
        int t = cv + k - 3;
        t += (t < 0) ? nv : 0;
        t -= (t >= nv) ? nv : 0;
        ov[k] = (t - cv) * sv;
    }

#define SALT_OCC(du, dv) (s[(int)base + ou[(du) + 2] + ov[(dv) + 3]] != 0)
#define SALT_MASK(bu, bv)                                                                    \
    ((SALT_OCC((bu) + 2, (bv) - 1) || SALT_OCC((bu) - 1, (bv) + 2) ? SALT_PP : 0) |          \
     (SALT_OCC((bu) + 2, (bv) + 1) || SALT_OCC((bu) - 1, (bv) - 2) ? SALT_PM : 0) |          \
     (SALT_OCC((bu) - 2, (bv) - 1) || SALT_OCC((bu) + 1, (bv) + 2) ? SALT_MP : 0) |          \
     (SALT_OCC((bu) - 2, (bv) + 1) || SALT_OCC((bu) + 1, (bv) - 2) ? SALT_MM : 0))

    const int m = SALT_MASK(0, 0);
    // Only the du = +1 end of a pair acts, and it writes both cells.
    int dv;
    if (m == SALT_PP) {
        if (SALT_MASK(1, 1) != SALT_MM) return;
        dv = 1;
    } else if (m == SALT_PM) {
        if (SALT_MASK(1, -1) != SALT_MP) return;
        dv = -1;
    } else {
        return;
    }
    const int d = (int)base + ou[3] + ov[dv + 3];
    const signed char a = s[base];
    s[base] = s[d];
    s[d] = a;
#undef SALT_OCC
#undef SALT_MASK
}
