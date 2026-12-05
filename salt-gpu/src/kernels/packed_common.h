// Bit-packed Busy Box phase, shared by CUDA and Metal; a transcription of
// packed.rs. The including file defines GLOBAL, THREAD (address spaces), DEVFN
// and U64. One thread per 64-cell word; src -> dst (double buffered).
//
// Layout: planes x nz x ny x nwx words, word w of row (y, z) holds x = 64w .. 64w+63
// (bit i = x 64w+i). Plane 0 is occupancy, the rest carry state bits.

struct SaltRows {
    int wx, wxm, wxp;    // this word and its wrapped x neighbours
    int y[7], z[7];      // wrapped row bases for dy, dz in -3..3
    unsigned pw;         // words per plane
};

// Bit i of the result = cell at x-offset dx from bit i, in plane pl at row offset (dy, dz).
DEVFN U64 salt_get(const GLOBAL U64* src, THREAD const SaltRows& r, int pl, int dx, int dy, int dz) {
    const unsigned base = (unsigned)pl * r.pw + (unsigned)(r.z[dz + 3] + r.y[dy + 3]);
    const U64 w = src[base + r.wx];
    if (dx == 0) return w;
    if (dx > 0) return (w >> dx) | (src[base + r.wxp] << (64 - dx));
    return (w << -dx) | (src[base + r.wxm] >> (64 + dx));
}

// In-plane offset (du, dv) -> (dx, dy, dz) for plane axes U, V.
#define SALT_DX(U, V, du, dv) ((U) == 0 ? (du) : 0)
#define SALT_DY(U, V, du, dv) (((U) == 1 ? (du) : 0) + ((V) == 1 ? (dv) : 0))
#define SALT_DZ(U, V, du, dv) ((V) == 2 ? (dv) : 0)

template <int U, int V>
DEVFN U64 salt_at(const GLOBAL U64* src, THREAD const SaltRows& r, int pl, int du, int dv) {
    return salt_get(src, r, pl, SALT_DX(U, V, du, dv), SALT_DY(U, V, du, dv), SALT_DZ(U, V, du, dv));
}

// Single-edge words of the cells at in-plane offset (bu, bv): out[k] has a bit
// where edge k (PP, PM, MP, MM) is that cell's only proposed edge.
template <int U, int V>
DEVFN void salt_singles(const GLOBAL U64* src, THREAD const SaltRows& r, int bu, int bv, THREAD U64* out) {
#define O(du, dv) salt_at<U, V>(src, r, 0, bu + (du), bv + (dv))
    const U64 pp = O(2, -1) | O(-1, 2);
    const U64 pm = O(2, 1) | O(-1, -2);
    const U64 mp = O(-2, -1) | O(1, 2);
    const U64 mm = O(-2, 1) | O(1, -2);
#undef O
    out[0] = pp & ~(pm | mp | mm);
    out[1] = pm & ~(pp | mp | mm);
    out[2] = mp & ~(pp | pm | mm);
    out[3] = mm & ~(pp | pm | mp);
}

template <int U, int V>
DEVFN void salt_packed_word(const GLOBAL U64* src, GLOBAL U64* dst, int nwx, int ny, int nz, int act,
                            int planes, unsigned idx) {
    SaltRows r;
    r.pw = (unsigned)nwx * (unsigned)ny * (unsigned)nz;
    if (idx >= r.pw) return;
    r.wx = (int)(idx % (unsigned)nwx);
    const int y = (int)(idx / (unsigned)nwx % (unsigned)ny);
    const int z = (int)(idx / ((unsigned)nwx * (unsigned)ny));
    r.wxm = r.wx == 0 ? nwx - 1 : r.wx - 1;
    r.wxp = r.wx == nwx - 1 ? 0 : r.wx + 1;
    for (int k = 0; k < 7; k++) {
        int t = y + k - 3;
        t += t < 0 ? ny : 0;
        t -= t >= ny ? ny : 0;
        r.y[k] = t * nwx;
        t = z + k - 3;
        t += t < 0 ? nz : 0;
        t -= t >= nz ? nz : 0;
        r.z[k] = t * ny * nwx;
    }

    const U64 passive = ((1 - act + y + z) & 1) == 0 ? (U64)0x5555555555555555ull : (U64)0xaaaaaaaaaaaaaaaaull;
    U64 e0[4];
    salt_singles<U, V>(src, r, 0, 0, e0);
    // Direction k: partner offset (du[k], dv[k]); the partner's edge back is 3 - k.
    const int du[4] = {1, 1, -1, -1};
    const int dv[4] = {1, -1, 1, -1};
    U64 s[4];
    U64 any = 0;
    for (int k = 0; k < 4; k++) {
        s[k] = e0[k] & passive;
        if (s[k] != 0) {
            U64 e[4];
            salt_singles<U, V>(src, r, du[k], dv[k], e);
            s[k] &= e[3 - k];
        }
        any |= s[k];
    }
    for (int pl = 0; pl < planes; pl++) {
        U64 w = salt_at<U, V>(src, r, pl, 0, 0);
        if (any != 0) {
            w &= ~any;
            for (int k = 0; k < 4; k++)
                if (s[k] != 0) w |= s[k] & salt_at<U, V>(src, r, pl, du[k], dv[k]);
        }
        dst[(unsigned)pl * r.pw + idx] = w;
    }
}
