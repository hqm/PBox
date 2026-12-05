// Standalone check of src/kernels/salt.cu without Rust:
//   nvcc -O3 -arch=native -I src/kernels tests/cuda_harness.cu -o salt_harness
//   ./salt_harness seed.bin NX NY NZ PHASES [packed]   # prints FNV-1a checksums
// Compare with: salt run --engine cpu --seed ... --steps PHASES (same checksum).
#include <cstdio>
#include <cstdlib>
#include <vector>
#include <algorithm>
#include <cstring>
#include <cuda_runtime.h>
#include "../src/kernels/salt.cu"

static unsigned long long fnv(const std::vector<signed char>& v) {
    unsigned long long h = 0xcbf29ce484222325ull;
    for (signed char c : v) { h ^= (unsigned char)c; h *= 0x100000001b3ull; }
    return h;
}

// Same layout as packed.rs: plane 0 occupancy, 1 sign, 2.. bits of |s| - 1.
static int planes_for(const std::vector<signed char>& v) {
    int mx = 0; bool neg = false;
    for (signed char c : v) { mx = std::max(mx, abs((int)c)); neg |= c < 0; }
    if (mx <= 1) return neg ? 2 : 1;
    int b = 0; while ((1 << b) < mx) b++;  // bits for mx - 1
    return 2 + b;
}
static std::vector<unsigned long long> pack(const std::vector<signed char>& v, int planes) {
    size_t pw = v.size() / 64;
    std::vector<unsigned long long> w(pw * planes, 0);
    for (size_t i = 0; i < v.size(); i++) {
        int c = v[i]; if (!c) continue;
        unsigned long long bit = 1ull << (i % 64); size_t word = i / 64;
        w[word] |= bit;
        int mag = abs(c) - 1;
        for (int p = 1; p < planes; p++)
            if (p == 1 ? c < 0 : ((mag >> (p - 2)) & 1)) w[p * pw + word] |= bit;
    }
    return w;
}
static void unpack(const std::vector<unsigned long long>& w, int planes, std::vector<signed char>& v) {
    size_t pw = v.size() / 64;
    for (size_t i = 0; i < v.size(); i++) {
        size_t word = i / 64; int b = i % 64;
        if (!((w[word] >> b) & 1)) { v[i] = 0; continue; }
        bool neg = planes > 1 && ((w[pw + word] >> b) & 1);
        int mag = 0;
        for (int p = 2; p < planes; p++) mag |= (int)((w[p * pw + word] >> b) & 1) << (p - 2);
        v[i] = (signed char)(neg ? -(mag + 1) : mag + 1);
    }
}

static int run_packed(std::vector<signed char>& h, int nx, int ny, int nz, int phases) {
    unsigned long long seed_sum = fnv(h);
    int planes = planes_for(h), nwx = nx / 64;
    std::vector<unsigned long long> w = pack(h, planes);
    size_t bytes = w.size() * 8, pw = w.size() / planes;
    unsigned long long *a, *b;
    cudaMalloc(&a, bytes); cudaMalloc(&b, bytes);
    cudaMemcpy(a, w.data(), bytes, cudaMemcpyHostToDevice);
    int block = 256, grid = (int)((pw + block - 1) / block);
    auto phase = [&](int clock) {
        int ph = ((clock % 6) + 6) % 6, act = ph & 1;
        if (ph == 0 || ph == 3) packed_xy<<<grid, block>>>(a, b, nwx, ny, nz, act, planes);
        else if (ph == 1 || ph == 4) packed_yz<<<grid, block>>>(a, b, nwx, ny, nz, act, planes);
        else packed_xz<<<grid, block>>>(a, b, nwx, ny, nz, act, planes);
        std::swap(a, b);
    };
    cudaEvent_t t0, t1;
    cudaEventCreate(&t0); cudaEventCreate(&t1);
    cudaEventRecord(t0);
    for (int c = 0; c < phases; c++) phase(c);
    cudaEventRecord(t1);
    cudaEventSynchronize(t1);
    float ms; cudaEventElapsedTime(&ms, t0, t1);
    cudaMemcpy(w.data(), a, bytes, cudaMemcpyDeviceToHost);
    unpack(w, planes, h);
    printf("packed (%d planes) forward %d phases: checksum %016llx  %.4f ms/phase  %.1f Gcell-phases/s\n", planes,
           phases, fnv(h), ms / phases, (double)h.size() * phases / (ms * 1e6));
    for (int c = phases - 1; c >= 0; c--) phase(c);
    cudaMemcpy(w.data(), a, bytes, cudaMemcpyDeviceToHost);
    unpack(w, planes, h);
    printf("backward: %s\n", fnv(h) == seed_sum ? "restored seed" : "DID NOT restore seed");
    cudaError_t e = cudaGetLastError();
    if (e != cudaSuccess) { printf("CUDA error: %s\n", cudaGetErrorString(e)); return 1; }
    return 0;
}

int main(int argc, char** argv) {
    if (argc < 6) { fprintf(stderr, "usage: %s seed.bin nx ny nz phases\n", argv[0]); return 2; }
    int nx = atoi(argv[2]), ny = atoi(argv[3]), nz = atoi(argv[4]), phases = atoi(argv[5]);
    size_t n = (size_t)nx * ny * nz;
    std::vector<signed char> h(n);
    if (strncmp(argv[1], "random:", 7) == 0) {  // random:DENSITY, for big benchmarks
        double density = atof(argv[1] + 7);
        unsigned long long r = 0x9e3779b97f4a7c15ull, th = (unsigned long long)(density * 4294967295.0);
        for (size_t i = 0; i < n; i++) {
            r ^= r << 13; r ^= r >> 7; r ^= r << 17;
            h[i] = (r & 0xffffffffull) < th ? 1 : 0;
        }
    } else {
        FILE* f = fopen(argv[1], "rb");
        if (!f || fread(h.data(), 1, n, f) != n) { fprintf(stderr, "bad seed file\n"); return 1; }
        fclose(f);
    }
    if (argc > 6) return run_packed(h, nx, ny, nz, phases);
    unsigned long long seed_sum = fnv(h);
    signed char* d;
    cudaMalloc(&d, n);
    cudaMemcpy(d, h.data(), n, cudaMemcpyHostToDevice);
    dim3 block(64, 4), grid((nx / 2 + 63) / 64, (ny + 3) / 4, nz);
    auto phase = [&](int clock) {
        int ph = ((clock % 6) + 6) % 6, act = ph & 1;
        if (ph == 0 || ph == 3) salt_xy<<<grid, block>>>(d, nx, ny, nz, act);
        else if (ph == 1 || ph == 4) salt_yz<<<grid, block>>>(d, nx, ny, nz, act);
        else salt_xz<<<grid, block>>>(d, nx, ny, nz, act);
    };
    cudaEvent_t t0, t1;
    cudaEventCreate(&t0); cudaEventCreate(&t1);
    cudaEventRecord(t0);
    for (int c = 0; c < phases; c++) phase(c);
    cudaEventRecord(t1);
    cudaEventSynchronize(t1);
    float ms; cudaEventElapsedTime(&ms, t0, t1);
    cudaMemcpy(h.data(), d, n, cudaMemcpyDeviceToHost);
    printf("forward %d phases: checksum %016llx  %.3f ms/phase  %.2f Gcell-phases/s\n",
           phases, fnv(h), ms / phases, (double)n * phases / (ms * 1e6));
    for (int c = phases - 1; c >= 0; c--) phase(c);
    cudaMemcpy(h.data(), d, n, cudaMemcpyDeviceToHost);
    printf("backward: %s\n", fnv(h) == seed_sum ? "restored seed" : "DID NOT restore seed");
    cudaError_t e = cudaGetLastError();
    if (e != cudaSuccess) { printf("CUDA error: %s\n", cudaGetErrorString(e)); return 1; }
    return 0;
}
