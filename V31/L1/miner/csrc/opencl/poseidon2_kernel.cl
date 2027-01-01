// Quantus QPoW mining kernel — OpenCL 1.2 port of the CUDA kernel
// (csrc/cuda/poseidon2_kernel.cu, itself a port of upstream quantus-miner
// engine-cuda `mining.cu` G2) onto the Trinity buffer ABI.
//
// Buffers (all u32):
//   results[9]         : [0]=candidate count (atomicAdd), [1..9]=logical
//                        indices of up to MAX_HITS candidates
//   prestate[24]       : 12 felts as LE u32 pairs — sponge state after the
//                        initial external linear layer + round-0 constants,
//                        covering header + nonce_be[0..56] (host-computed
//                        `mining_prestate_low64`)
//   start_nonce[16]    : U512 LE limbs — batch base nonce; only the low 64
//                        bits advance (host caps batches at the carry)
//   difficulty_target[16] : U512 LE limbs
//   dispatch_config[3] : {total_threads, nonces_per_thread, total_nonces}
//
// Correctness contract (same as upstream/CUDA): `reduce128` keeps the CUDA
// fold semantics — sums can land at most one EPS off a canonical residue on
// ~2^-33 rare carries. A wrong hash below target is rejected by the host
// CPU re-verification; a wrong hash for a valid nonce is simply missed.

#pragma OPENCL EXTENSION cl_khr_global_int32_base_atomics : enable

// Tunable unroll factors (host injects -DQPOW_IUNROLL / -DQPOW_EUNROLL via
// ZION_OCL_BUILD_OPTS; defaults preserve the original behaviour).
#ifndef QPOW_IUNROLL
#define QPOW_IUNROLL 1
#define QPOW_IUNROLL_DEFAULT
#endif
#ifndef QPOW_EUNROLL
#define QPOW_EUNROLL 1
#endif

typedef uint u32;
typedef ulong u64;

#ifndef QPOW_GCN_NATIVE
#define QPOW_GCN_NATIVE 0
#endif
#if QPOW_GCN_NATIVE
#if defined(QPOW_GCN_WAVE32)
#define QPOW_ASM_VCC "vcc_lo"
#define QPOW_ASM_ADDC "v_add_co_ci_u32_e64"
#define QPOW_ASM_SUBBREV "v_subrev_co_ci_u32_e32"
#define QPOW_ASM_SUBB "v_sub_co_ci_u32_e64"
typedef u32 QpowCarryMask;
#else
#define QPOW_ASM_VCC "vcc"
#define QPOW_ASM_ADDC "v_addc_co_u32_e64"
#define QPOW_ASM_SUBBREV "v_subbrev_co_u32_e32"
#define QPOW_ASM_SUBB "v_subb_co_u32_e64"
typedef u64 QpowCarryMask;
#endif
#endif

#define MAX_HITS 8

__constant const u64 P64 = 0xFFFFFFFF00000001UL;
__constant const u64 EPS64 = 0xFFFFFFFFUL;
#define EPS32 0xFFFFFFFFu

// Round-constant tables carry one extra zero row (RC_INITIAL's last row holds
// the first internal constant in slot 0) so the round loops index them
// without per-round selects.
__constant const u64 RC_INTERNAL[23] = {
    0x97f7798a784ad863UL, 0xd1d2bf082f60d4f0UL, 0x69a377a79f9ad206UL,
    0xa9d06906a3858e24UL, 0x295275001eede5b5UL, 0x5874e441117bd746UL,
    0x8a084bbba8ed86ccUL, 0x3defd7645cde6425UL, 0x3998cfe6871cc137UL,
    0x3e52ef8bca48314aUL, 0x964a209f85dc9eccUL, 0x3fcc9ee82cc4577eUL,
    0x8e79b4a5d0096d6dUL, 0x8492362ad2392556UL, 0xee72f470262574d6UL,
    0x1e0e18496da2444aUL, 0x0f3a74bf215eaac6UL, 0x1b061b76a1c0ded3UL,
    0x192c42d86803d7a6UL, 0xf6d49ff997ae0260UL, 0x3ec372e7a0fa3786UL,
    0x5538cdf4f23445d3UL, 0UL};

__constant const u64 RC_INITIAL[5][12] = {
    {0xc002e770975b1607UL, 0xbca51a8dfe14593aUL, 0x72938dfbe774f7f9UL,
     0xe4f2fe29e03234acUL, 0xd5e0ba2f541b6449UL, 0xec33b868f3cc46c1UL,
     0x486dcb55419d475aUL, 0x6c1cb2a358cc24f1UL, 0xe3f30d509a1436bbUL,
     0xd9a64f068dca7c29UL, 0xe59b3f57aabba1aeUL, 0x2a3dd4505b478fdcUL},
    {0xada1f8dc7676ed25UL, 0x2711aa8b5509d516UL, 0x4ae6acd0c9c92897UL,
     0x56eb3d6b5256d67aUL, 0x1f7a9d55923bf51eUL, 0x3600427d397a7f68UL,
     0xe5076df75b72c3d0UL, 0xfcd59aa12c6090adUL, 0xcd895e8c68b57a9eUL,
     0x41df7ef9d730ae3eUL, 0xee3e2b889abe977dUL, 0xd29bb7edbeb9c405UL},
    {0x7d5c08eef608e382UL, 0x89ae889caaf0802cUL, 0xb35a8e976d2af617UL,
     0xdb14234eafaf5173UL, 0x78f04462d48b1c98UL, 0x265293b0e47ce88aUL,
     0x999a649b69b9d32fUL, 0x64b0a186698e01d3UL, 0xee0b22d0dfae8bb8UL,
     0x4fd53e50ca04a7eeUL, 0x5762bfe181f25047UL, 0xf51593e2beb5e3bdUL},
    {0x1e5e2b5760e32477UL, 0x622462a1f9aaaeedUL, 0xaa284b3ecdb222aeUL,
     0x63c8e72f542bf3fcUL, 0x3ba588cacb43b5e0UL, 0x23eda6f3c99150ddUL,
     0xaad3bea4baac9a5aUL, 0xe9da8d699b94184aUL, 0xcdb13f4cd93e024cUL,
     0x902cbd0956f655e3UL, 0x5b4e40ffc759532fUL, 0xde795c20a2357af7UL},
    {0x97f7798a784ad863UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL,
     0UL, 0UL, 0UL}};

__constant const u64 RC_TERMINAL[5][12] = {
    {0x7b72c539e0ea4c6eUL, 0x144573dae2ce9976UL, 0x802028b68f35fc88UL,
     0x6d36c5022c4fe7c2UL, 0xa205d0ffa9b9def3UL, 0xf6e7e38b1ea6ba2fUL,
     0x34f7909ae5258d64UL, 0xb0464d9d77b97fcaUL, 0x64ddb9d5de7e00a6UL,
     0x0ed0d75c27975d97UL, 0x1cbb36f11127338bUL, 0x6673e505cfd0b6baUL},
    {0x605f902830872e01UL, 0x3fd5eb927e95fe4fUL, 0xe81025b5a24c69cdUL,
     0xf7d0ce75de23f74eUL, 0xf39942b6a8585089UL, 0x6d808a08f7b71df6UL,
     0xf8806b6588f49a8bUL, 0x57df2d8c2a32107aUL, 0x16e7c2074d654a2dUL,
     0x213de241fcf33835UL, 0xb0f2b8905a0976f6UL, 0xd8e3cf2bbd355417UL},
    {0xe498691679d9330fUL, 0x763b45d2a3821b28UL, 0x0908bf65eb0a1f0dUL,
     0x7691eb2d194b24f4UL, 0x0e43551233ae13b2UL, 0x93c393dbfc2fe76fUL,
     0x98f607485d48cdeaUL, 0xe3d95f30309819c0UL, 0x1ef581a93eaf6acfUL,
     0x0b24c1b7a030fca4UL, 0x624370be5670b327UL, 0x5f1e28615a11e486UL},
    {0xfe04051f909e042bUL, 0x7257e5b147fd3803UL, 0xe6ae134bb82f2e78UL,
     0x5711fd5cf4784511UL, 0xf83a42660c08c0bcUL, 0x2cd8c96d9a3ce855UL,
     0x7d2ffb1bb0e17271UL, 0x85ae1528caea3811UL, 0x52a345d5c7adb0b8UL,
     0x504c4c51f3faee94UL, 0xbce34a649cfccaf9UL, 0xe0a3389266fb6dc9UL},
    {0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL, 0UL}};

__constant const u64 MDS_DIAG[12] = {
    0xc3b6c08e23ba9300UL, 0xd84b5de94a324fb6UL, 0x0d0c371c5b35b84fUL,
    0x7964f570e7188037UL, 0x5daf18bbd996604bUL, 0x6743bc47b9595257UL,
    0x5528b9362c59bb70UL, 0xac45e25b7127b68bUL, 0xa2077d7dfbb606b5UL,
    0xf3faac6faee378aeUL, 0x0c6388b51545e883UL, 0xd27dbb6944917b60UL};

// a + b mod p with the single 2^64 -> EPS carry fold. Same uncorrected
// second-order wrap as the CUDA mad.cc chain.
static inline u64 gf64_add(u64 a, u64 b) {
#if QPOW_GCN_NATIVE
    u32 lo, hi, eps;
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %5\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %4, %6, " QPOW_ASM_VCC "\n\t"
        "v_cndmask_b32_e64 %2, 0, -1, " QPOW_ASM_VCC "\n\t"
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %0, %2\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %1, 0, " QPOW_ASM_VCC
        : "=&v"(lo), "=&v"(hi), "=&v"(eps)
        : "v"((u32)a), "v"((u32)(a >> 32)), "v"((u32)b), "v"((u32)(b >> 32))
        : "vcc");
    return ((u64)hi << 32) | lo;
#else
    u64 s = a + b;
    if (s < a) {
        s += EPS64;
    }
    return s;
#endif
}

static inline void mul64wide(u64 a, u64 b, u32 *r0, u32 *r1, u32 *r2, u32 *r3) {
#if QPOW_GCN_NATIVE
    u32 a0 = (u32)a, a1 = (u32)(a >> 32);
    u32 b0 = (u32)b, b1 = (u32)(b >> 32);
    u64 p00 = (u64)a0 * b0;
    u64 p01 = (u64)a0 * b1;
    u64 p10 = (u64)a1 * b0;
    u64 p11 = (u64)a1 * b1;
    u32 m0, m1, mc, o1, o2, o3;
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %5\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %4, %6, " QPOW_ASM_VCC "\n\t"
        "v_cndmask_b32_e64 %2, 0, 1, " QPOW_ASM_VCC
        : "=&v"(m0), "=&v"(m1), "=&v"(mc)
        : "v"((u32)p01), "v"((u32)(p01 >> 32)), "v"((u32)p10), "v"((u32)(p10 >> 32))
        : "vcc");
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %4\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %5, %6, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_ADDC " %2, " QPOW_ASM_VCC ", %7, %8, " QPOW_ASM_VCC
        : "=&v"(o1), "=&v"(o2), "=&v"(o3)
        : "v"((u32)(p00 >> 32)), "v"(m0), "v"((u32)p11), "v"(m1), "v"((u32)(p11 >> 32)), "v"(mc)
        : "vcc");
    *r0 = (u32)p00;
    *r1 = o1;
    *r2 = o2;
    *r3 = o3;
#else
    u64 lo = a * b;
    u64 hi = mul_hi(a, b);
    *r0 = (u32)lo;
    *r1 = (u32)(lo >> 32);
    *r2 = (u32)hi;
    *r3 = (u32)(hi >> 32);
#endif
}

// 128 -> 64 bit fold using 2^64 = EPS and 2^96 = -1 (mod p):
//   value = (r1:r0) + r2*EPS - r3 (mod p), with the carry k of the first
//   sum folded as k*2^32 - k. The wrap of the +k<<32 add is deliberately
//   uncorrected (~2^-33 rare — same trade as the CUDA original): a slipped
//   residue is a missed/bogus hash for one nonce and the host re-verifies
//   every recorded candidate on the CPU. Verified bit-exact against the
//   true 128-bit mod-p reduction on 300k random inputs (host mirror test).
static inline u64 reduce128(u32 r0, u32 r1, u32 r2, u32 r3) {
#if QPOW_GCN_NATIVE
    u32 lo, hi, term, k;
    __asm__(
        "v_sub_co_u32 %0, " QPOW_ASM_VCC ", %4, %6\n\t"
        QPOW_ASM_SUBBREV " %2, " QPOW_ASM_VCC ", 0, %6, " QPOW_ASM_VCC "\n\t"
        "v_add_co_u32 %1, " QPOW_ASM_VCC ", %5, %2\n\t"
        "v_cndmask_b32_e64 %3, 0, 1, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_SUBB " %0, " QPOW_ASM_VCC ", %0, %7, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_SUBBREV " %1, " QPOW_ASM_VCC ", 0, %1, " QPOW_ASM_VCC "\n\t"
        "v_add3_u32 %1, %1, %3, 0"
        : "=&v"(lo), "=&v"(hi), "=&v"(term), "=&v"(k)
        : "v"(r0), "v"(r1), "v"(r2), "v"(r3) : "vcc");
    return ((u64)hi << 32) | lo;
#else
    u64 x0 = ((u64)r1 << 32) | (u64)r0;
    u64 s = x0 + (u64)r2 * EPS64;
    u32 k = (s < x0) ? 1u : 0u;
    s += (u64)k << 32;
    s -= (u64)r3 + k;
    return s;
#endif
}

static inline u64 gf64_mul(u64 a, u64 b) {
    u32 r0, r1, r2, r3;
    mul64wide(a, b, &r0, &r1, &r2, &r3);
    return reduce128(r0, r1, r2, r3);
}

// Three partial products instead of four: (a1:a0)^2 = a0^2 + a0*a1*2^33 +
// a1^2*2^64 — assembled as an exact 128-bit value.
static inline u64 gf64_sqr(u64 a) {
#if QPOW_GCN_NATIVE
    u32 a0 = (u32)a, a1 = (u32)(a >> 32);
    u64 ll = (u64)a0 * a0;
    u64 lh = (u64)a0 * a1;
    u64 hh = (u64)a1 * a1;
    u64 mid = lh << 1;
    u32 r1, r2, r3;
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %4\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %5, %6, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_ADDC " %2, " QPOW_ASM_VCC ", %7, %8, " QPOW_ASM_VCC
        : "=&v"(r1), "=&v"(r2), "=&v"(r3)
        : "v"((u32)(ll >> 32)), "v"((u32)mid), "v"((u32)hh), "v"((u32)(mid >> 32)), "v"((u32)(hh >> 32)), "v"((u32)(lh >> 63))
        : "vcc");
    return reduce128((u32)ll, r1, r2, r3);
#else
    u64 a0 = (u32)a, a1 = a >> 32;
    u64 ll = a0 * a0;
    u64 lh = a0 * a1;
    u64 hh = a1 * a1;
    u64 lo = ll + (lh << 33);
    u64 hi = hh + (lh >> 31) + ((lo < ll) ? 1u : 0u);
    return reduce128((u32)lo, (u32)(lo >> 32), (u32)hi, (u32)(hi >> 32));
#endif
}

// x^7 with a depth-3 chain: x3 and x4 come from x2 in parallel.
static inline u64 gf64_sbox(u64 x) {
    u64 x2 = gf64_sqr(x);
    u64 x3 = gf64_mul(x2, x);
    u64 x4 = gf64_sqr(x2);
    return gf64_mul(x4, x3);
}

static inline u64 gf64_canon(u64 a) {
    return a - ((a >= P64) ? P64 : 0UL);
}

typedef struct {
    u32 l0;
    u32 l1;
    u32 h;
} Wide;

static inline Wide wide_from(u64 x) {
    Wide w;
    w.l0 = (u32)x;
    w.l1 = (u32)(x >> 32);
    w.h = 0;
    return w;
}

static inline void wide_add(Wide *w, u64 x) {
#if QPOW_GCN_NATIVE
    u32 lo, hi, top;
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %6\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %4, %7, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_ADDC " %2, " QPOW_ASM_VCC ", %5, 0, " QPOW_ASM_VCC
        : "=&v"(lo), "=&v"(hi), "=&v"(top)
        : "v"(w->l0), "v"(w->l1), "v"(w->h), "v"((u32)x), "v"((u32)(x >> 32))
        : "vcc");
    w->l0 = lo;
    w->l1 = hi;
    w->h = top;
#else
    u64 s = (u64)w->l0 + (u32)x;
    w->l0 = (u32)s;
    u64 t = (u64)w->l1 + (u32)(x >> 32) + (u32)(s >> 32);
    w->l1 = (u32)t;
    w->h += (u32)(t >> 32);
#endif
}

static inline void wide_add_wide(Wide *w, Wide x) {
#if QPOW_GCN_NATIVE
    u32 lo, hi, top;
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %6\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %4, %7, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_ADDC " %2, " QPOW_ASM_VCC ", %5, %8, " QPOW_ASM_VCC
        : "=&v"(lo), "=&v"(hi), "=&v"(top)
        : "v"(w->l0), "v"(w->l1), "v"(w->h), "v"(x.l0), "v"(x.l1), "v"(x.h)
        : "vcc");
    w->l0 = lo;
    w->l1 = hi;
    w->h = top;
#else
    u64 s = (u64)w->l0 + x.l0;
    w->l0 = (u32)s;
    u64 t = (u64)w->l1 + x.l1 + (u32)(s >> 32);
    w->l1 = (u32)t;
    w->h += x.h + (u32)(t >> 32);
#endif
}

// A 96-bit lane is a 128-bit value with a zero top word.
static inline u64 wide_reduce(Wide w) {
    return reduce128(w.l0, w.l1, w.h, 0u);
}

static inline void add128_wide(u32 *r0, u32 *r1, u32 *r2, u32 *r3, Wide w) {
#if QPOW_GCN_NATIVE
    u32 o0, o1, o2, o3;
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %4, %8\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %5, %9, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_ADDC " %2, " QPOW_ASM_VCC ", %6, %10, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_ADDC " %3, " QPOW_ASM_VCC ", %7, 0, " QPOW_ASM_VCC
        : "=&v"(o0), "=&v"(o1), "=&v"(o2), "=&v"(o3)
        : "v"(*r0), "v"(*r1), "v"(*r2), "v"(*r3), "v"(w.l0), "v"(w.l1), "v"(w.h)
        : "vcc");
    *r0 = o0;
    *r1 = o1;
    *r2 = o2;
    *r3 = o3;
#else
    u64 s = (u64)(*r0) + w.l0;
    *r0 = (u32)s;
    u64 t = (u64)(*r1) + w.l1 + (u32)(s >> 32);
    *r1 = (u32)t;
    u64 u = (u64)(*r2) + w.h + (u32)(t >> 32);
    *r2 = (u32)u;
    *r3 += (u32)(u >> 32);
#endif
}

// a * b + w as a 128-bit value. Same accumulation as the CUDA mad.wide
// chain — the 96-bit addend rides in the partial-product accumulation.
// Requires b < 2^64 - 2^59 (true for MDS_DIAG) and w.h small.
static inline void mul128_add_wide(u64 a, u64 b, Wide w, u32 *r0, u32 *r1,
                                   u32 *r2, u32 *r3) {
#if QPOW_GCN_NATIVE
    u32 a0 = (u32)a, a1 = (u32)(a >> 32), b0 = (u32)b, b1 = (u32)(b >> 32);
    u64 p00 = (u64)a0 * b0 + (u64)w.l0;
    u64 p01 = (u64)a0 * b1;
    u64 p10 = (u64)a1 * b0 + (u64)w.l1;
    u64 p11 = (u64)a1 * b1 + (u64)w.h;
    u32 m0, m1, mc, o1, o2, o3;
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %5\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %4, %6, " QPOW_ASM_VCC "\n\t"
        "v_cndmask_b32_e64 %2, 0, 1, " QPOW_ASM_VCC
        : "=&v"(m0), "=&v"(m1), "=&v"(mc)
        : "v"((u32)p01), "v"((u32)(p01 >> 32)), "v"((u32)p10), "v"((u32)(p10 >> 32))
        : "vcc");
    __asm__(
        "v_add_co_u32 %0, " QPOW_ASM_VCC ", %3, %4\n\t"
        QPOW_ASM_ADDC " %1, " QPOW_ASM_VCC ", %5, %6, " QPOW_ASM_VCC "\n\t"
        QPOW_ASM_ADDC " %2, " QPOW_ASM_VCC ", %7, %8, " QPOW_ASM_VCC
        : "=&v"(o1), "=&v"(o2), "=&v"(o3)
        : "v"((u32)(p00 >> 32)), "v"(m0), "v"((u32)p11), "v"(m1), "v"((u32)(p11 >> 32)), "v"(mc)
        : "vcc");
    *r0 = (u32)p00;
    *r1 = o1;
    *r2 = o2;
    *r3 = o3;
#else
    u64 lo = a * b;
    u64 hi = mul_hi(a, b);
    u32 c0 = (u32)lo, c1 = (u32)(lo >> 32), c2 = (u32)hi, c3 = (u32)(hi >> 32);
    u64 s = (u64)c0 + w.l0;
    c0 = (u32)s;
    u64 t = (u64)c1 + w.l1 + (u32)(s >> 32);
    c1 = (u32)t;
    u64 u = (u64)c2 + w.h + (u32)(t >> 32);
    c2 = (u32)u;
    c3 += (u32)(u >> 32);
    *r0 = c0;
    *r1 = c1;
    *r2 = c2;
    *r3 = c3;
#endif
}

static inline void ext_layer64(u64 *state, __constant const u64 *rc12) {
    Wide y[12];
#pragma unroll
    for (int chunk = 0; chunk < 3; chunk++) {
        int o = chunk * 4;
        u64 x0 = state[o];
        u64 x1 = state[o + 1];
        u64 x2 = state[o + 2];
        u64 x3 = state[o + 3];
        Wide t01 = wide_from(x0);
        wide_add(&t01, x1);
        Wide t23 = wide_from(x2);
        wide_add(&t23, x3);
        Wide t0123 = t01;
        wide_add_wide(&t0123, t23);
        Wide t01123 = t0123;
        wide_add(&t01123, x1);
        Wide t01233 = t0123;
        wide_add(&t01233, x3);
        y[o + 3] = t01233;
        wide_add(&y[o + 3], x0);
        wide_add(&y[o + 3], x0);
        y[o + 1] = t01123;
        wide_add(&y[o + 1], x2);
        wide_add(&y[o + 1], x2);
        y[o] = t01123;
        wide_add_wide(&y[o], t01);
        y[o + 2] = t01233;
        wide_add_wide(&y[o + 2], t23);
    }
    Wide sums[4];
#pragma unroll
    for (int k = 0; k < 4; k++) {
        sums[k] = y[k];
        wide_add_wide(&sums[k], y[k + 4]);
        wide_add_wide(&sums[k], y[k + 8]);
    }
#pragma unroll
    for (int i = 0; i < 12; i++) {
        Wide w = y[i];
        wide_add_wide(&w, sums[i % 4]);
        wide_add(&w, rc12[i]);
        state[i] = wide_reduce(w);
    }
}

// Software-pipelined internal round. `x` is this round's S-boxed element 0.
// Elements 1..11 are summed before x is needed, element 0's output comes out
// first so the caller can start the next S-box while the other 11 products
// retire, and the unreduced 96-bit row sum (plus rc0 for element 0) rides in
// the multiply accumulators. Returns the new element 0; updates state[1..11].
static inline u64 int_round_p(u64 *state, u64 x, u64 rc0) {
    Wide s = wide_from(state[1]);
#pragma unroll
    for (int i = 2; i < 12; i++) {
        wide_add(&s, state[i]);
    }
    wide_add(&s, x);
    Wide s0 = s;
    wide_add(&s0, rc0);
    u32 r0, r1, r2, r3;
    mul128_add_wide(x, MDS_DIAG[0], s0, &r0, &r1, &r2, &r3);
    u64 out0 = reduce128(r0, r1, r2, r3);
#pragma unroll
    for (int i = 1; i < 12; i++) {
        mul128_add_wide(state[i], MDS_DIAG[i], s, &r0, &r1, &r2, &r3);
        state[i] = reduce128(r0, r1, r2, r3);
    }
    return out0;
}

// ---------------------------------------------------------------------------
// RDNA (wave32) path — same arithmetic, scheduled for gfx10.
//
// Measured on gfx1010: v_mad_u64_u32 takes 4 cycles, everything else used here
// takes 1. The high half and the carry of a product are ready only about 4
// cycles later; reading them earlier stalls the whole SIMD, so a kernel with
// fewer instructions can still be slower. Hence:
//  - no product reads the high half of a fresh one; only the full 64-bit
//    accumulation a1*b0 + (a0*b1) is chained, which is free;
//  - products run in pairs and one fills the latency of the other. The order
//    below was found by timing permutations on the card and has no stalls:
//    46 cycles for two products, 42 for two squares. Do not reorder by eye;
//  - small addends ride in the products: a0*b0 + x and a0*b1 + y cannot
//    overflow. Round constants and the internal row sum cost nothing that way.
//    S-box constants are therefore moved in front of the linear layer
//    (RC_*_PRE = M_E^-1 * RC), stored as pairs {low word, high word};
//  - after the linear layer the top word is at most 28, so the fold is one
//    subtraction and one addition. It slips only when the low word is smaller
//    than that (~1e-8); such a nonce is missed, never misreported, because the
//    host re-verifies every candidate.
// ---------------------------------------------------------------------------
#if QPOW_GCN_NATIVE && defined(QPOW_GCN_WAVE32)
#ifndef QPOW_RDNA
#define QPOW_RDNA 1
#endif
#else
#undef QPOW_RDNA
#define QPOW_RDNA 0
#endif

#if QPOW_RDNA
#ifdef QPOW_IUNROLL_DEFAULT
#undef QPOW_IUNROLL
#define QPOW_IUNROLL 3
#endif
__constant const u64 RC_INITIAL_PRE[4][24] = {
    {0xf252cbabUL, 0x3b6c0020UL, 0xfe008e71UL, 0x366afdc7UL, 0x88e98c4cUL, 0xf519e8e2UL, 0x328c06faUL, 0x77c5992eUL, 0xe7155ac8UL, 0x1ca358a3UL, 0x2e5edc9cUL, 0xdeac9d46UL, 0xffcfcc1bUL, 0x8615ea0UL, 0x5ccac66aUL, 0x1b233867UL, 0xf9567669UL, 0xa1e68f6bUL, 0x79350429UL, 0x55dd09e1UL, 0x91f9c25eUL, 0xb5836df4UL, 0x9c15a7beUL, 0xabf836e8UL},
    {0xad0896f9UL, 0xd9cb9652UL, 0xfe06683aUL, 0xe03aea4bUL, 0xfa155d54UL, 0xbfbca2d6UL, 0x7d3e7c9fUL, 0x70419e80UL, 0x52fbdcc6UL, 0x15670e2eUL, 0x54b2b9f1UL, 0x1b11410bUL, 0xa5ea40bbUL, 0xcb7d71f3UL, 0x6000518bUL, 0x385b16e6UL, 0x7130f3b1UL, 0x76fe013UL, 0x4472375eUL, 0xf042a5b0UL, 0x9a16b308UL, 0x94e7352UL, 0x6b4ea842UL, 0xbff223bUL},
    {0xac2e8ad8UL, 0xf4f8023bUL, 0x8c3e11d6UL, 0xf3bef555UL, 0xa6006470UL, 0x586d5d08UL, 0x3c723db2UL, 0x76d6acf5UL, 0x741b23abUL, 0x59159ee9UL, 0xc3475abfUL, 0xa47bff31UL, 0x583e5d92UL, 0x351ba3bcUL, 0xbf9fc996UL, 0xdcfd6cc6UL, 0x4aaa4467UL, 0x47e13c69UL, 0x5282d685UL, 0x58272e27UL, 0xcad90821UL, 0xf370b9bfUL, 0x2eb6a8UL, 0xb81b4566UL},
    {0x37848e5eUL, 0x8eac9b2UL, 0x140ca2f1UL, 0x5a1a26caUL, 0x98ac8783UL, 0x9885aaa9UL, 0xd65c953aUL, 0x794fe8b9UL, 0xed7e7b37UL, 0xfd071218UL, 0x4ea6745bUL, 0x8ca1f311UL, 0xcd1bd2d5UL, 0x77d371c6UL, 0xde12398UL, 0x823ab26cUL, 0xed7e7b37UL, 0xfd071218UL, 0x4ea6745bUL, 0x8ca1f311UL, 0xcd1bd2d5UL, 0x77d371c6UL, 0xde12398UL, 0x823ab26cUL}};
__constant const u64 RC_TERMINAL_PRE[4][24] = {
    {0xe9d0f302UL, 0x1e9114c6UL, 0xe3d32c63UL, 0x3c753565UL, 0xc43a0661UL, 0x10c7da6cUL, 0xa3a08a47UL, 0xc25dc6c0UL, 0xd1953083UL, 0x1692bfd5UL, 0x4ddfde09UL, 0x3d65954eUL, 0x6dca7c85UL, 0xda7955dbUL, 0x6432a6b7UL, 0x99118809UL, 0xc4dd07beUL, 0xf3710509UL, 0x812934aeUL, 0xbadd7f9eUL, 0x312aa3c1UL, 0x4fdbda13UL, 0xc573c6bdUL, 0x14d939c6UL},
    {0xf1d26805UL, 0x6fb52c46UL, 0xa17cd93eUL, 0xb5d796fcUL, 0xf4068af9UL, 0xbb2d848cUL, 0x42a99ff2UL, 0xe405770dUL, 0x2aaec45fUL, 0x58106cf4UL, 0x1ff815a1UL, 0x2d0a48caUL, 0x9f1ecd29UL, 0x64e32ed1UL, 0x643bd086UL, 0x2dac2203UL, 0x79aa1fd2UL, 0x4e5dee31UL, 0xca6f5a95UL, 0xd030cb3dUL, 0xe857fc69UL, 0xe4f4b14bUL, 0x88a772a4UL, 0xe83e4247UL},
    {0x987a4643UL, 0xac1e2cd5UL, 0x8346ec31UL, 0xc184c94eUL, 0x9b541ffcUL, 0x3c27fd98UL, 0xa16b75b2UL, 0x52d8ee95UL, 0x53a60e34UL, 0x86d84c83UL, 0xfcc55accUL, 0x23fcc37dUL, 0xa113b523UL, 0x3ae65dc1UL, 0x3443c167UL, 0x71749dcbUL, 0x402e3ab9UL, 0xc3989173UL, 0x8fee0e80UL, 0xfa355a17UL, 0xaff8b060UL, 0x28e80b41UL, 0x4e794204UL, 0xe1b1a60aUL},
    {0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL, 0x0UL}};

// Register sets: P = a0*b0 (weight 1), M = a0*b1 + a1*b0 (2^32, carry in an
// SGPR), H = a1*b1 (2^64).
#define A_P "v[4:5]"
#define A_P0 "v4"
#define A_P1 "v5"
#define A_M "v[6:7]"
#define A_M0 "v6"
#define A_M1 "v7"
#define A_H "v[8:9]"
#define A_H0 "v8"
#define A_H1 "v9"
#define B_P "v[10:11]"
#define B_P0 "v10"
#define B_P1 "v11"
#define B_M "v[12:13]"
#define B_M0 "v12"
#define B_M1 "v13"
#define B_H "v[14:15]"
#define B_H0 "v14"
#define B_H1 "v15"

#define MAD(dst, carry, x, y, add) "v_mad_u64_u32 " dst ", " carry ", " x ", " y ", " add "\n\t"
#define ADDC(dst, co, x, y, ci) "v_add_co_ci_u32_e64 " dst ", " co ", " x ", " y ", " ci "\n\t"
#define SUBB(dst, co, x, y, ci) "v_sub_co_ci_u32_e64 " dst ", " co ", " x ", " y ", " ci "\n\t"
#define NOT(s) "s_not_b32 " s ", " s "\n\t"
#define LOSE "vcc_lo"

// Fold to 64 bits with 2^64 = 2^32 - 1 and 2^96 = -1 (mod p):
//   lo = P0 - H1 - c - (q + 2^32 cq),  hi = P1 + M0 + q,  q = M1 + H0 + carry.
// Each borrow of lo enters the next sum of hi as its complement, which leaves
// hi too large by 2; FOLD4 takes that back. Uncorrected wraps have probability
// ~2^-32, as in reduce128. c = carry of M, s and t = scratch masks.
#define FOLD1(T, c, s) SUBB(T##_P0, s, T##_P0, T##_H1, c)
#define FOLD2(T, s, t) NOT(s) ADDC(T##_P1, t, T##_P1, T##_M0, s) ADDC(T##_M1, t, T##_M1, T##_H0, t)
#define FOLD3(T, lo, s, t)                                                     \
    SUBB(T##_P0, s, T##_P0, T##_M1, t) NOT(s) ADDC(T##_P1, t, T##_P1, T##_M1, s) \
    SUBB(lo, LOSE, T##_P0, "0", t)
#define FOLD4(T, hi, t) ADDC(hi, LOSE, "-2", T##_P1, t)
#define FOLD(T, lo, hi, c, s, t) FOLD1(T, c, s) FOLD2(T, s, t) FOLD3(T, lo, s, t) FOLD4(T, hi, t)
#define DOUBLE_M(T, c, t)                                                      \
    "v_add_co_u32 " T##_M0 ", " t ", " T##_M0 ", " T##_M0 "\n\t"               \
    ADDC(T##_M1, c, T##_M1, T##_M1, t)

// %0..%3 results, %4 %5 carries of M, %6 %7 and %8 %9 scratch masks.
// x, y: addends with weights 1 and 2^32.
#define PAIR_MUL(a0, a1, b0, b1, ax, ay, c0, c1, d0, d1, cx, cy)               \
    MAD(A_P, LOSE, a0, b0, ax) MAD(A_M, LOSE, a0, b1, ay) MAD(A_M, "%4", a1, b0, A_M) \
    MAD(B_M, LOSE, c0, d1, cy) MAD(B_M, "%5", c1, d0, B_M)                     \
    MAD(A_H, LOSE, a1, b1, "0") MAD(B_H, LOSE, c1, d1, "0")                    \
    FOLD1(A, "%4", "%6") FOLD2(A, "%6", "%7") MAD(B_P, LOSE, c0, d0, cx)       \
    FOLD3(A, "%0", "%6", "%7") FOLD1(B, "%5", "%8") FOLD4(A, "%1", "%7")       \
    FOLD2(B, "%8", "%9") FOLD3(B, "%2", "%8", "%9") FOLD4(B, "%3", "%9")
#define PAIR_SQR(a0, a1, c0, c1)                                               \
    MAD(A_P, LOSE, a0, a0, "0") MAD(A_H, LOSE, a1, a1, "0") MAD(A_M, LOSE, a0, a1, "0") \
    DOUBLE_M(A, "%4", "%6")                                                    \
    MAD(B_P, LOSE, c0, c0, "0") MAD(B_M, LOSE, c0, c1, "0")                    \
    DOUBLE_M(B, "%5", "%8")                                                    \
    FOLD1(A, "%4", "%6") FOLD2(A, "%6", "%7") MAD(B_H, LOSE, c1, c1, "0")      \
    FOLD3(A, "%0", "%6", "%7") FOLD4(A, "%1", "%7") FOLD(B, "%2", "%3", "%5", "%8", "%9")
// a*b + (x, y) next to c^2
#define PAIR_MUL_SQR(a0, a1, b0, b1, ax, ay, c0, c1)                           \
    MAD(A_M, LOSE, a0, b1, ay) MAD(A_P, LOSE, a0, b0, ax) MAD(A_M, "%4", a1, b0, A_M) \
    MAD(A_H, LOSE, a1, b1, "0")                                                \
    MAD(B_P, LOSE, c0, c0, "0") MAD(B_M, LOSE, c0, c1, "0") MAD(B_H, LOSE, c1, c1, "0") \
    DOUBLE_M(B, "%5", "%8") FOLD(A, "%0", "%1", "%4", "%6", "%7") FOLD(B, "%2", "%3", "%5", "%8", "%9")

#define RDNA_PAIR(ra, rb, body, ...)                                           \
    u32 l0, h0, l1, h1, s0, s1, s2, s3, s4, s5;                                \
    __asm__(body : "=&v"(l0), "=&v"(h0), "=&v"(l1), "=&v"(h1), "=&s"(s0), "=&s"(s1), \
            "=&s"(s2), "=&s"(s3), "=&s"(s4), "=&s"(s5)                         \
            : __VA_ARGS__                                                      \
            : "vcc", "scc", "v4", "v5", "v6", "v7", "v8", "v9", "v10", "v11", "v12", "v13", "v14", "v15"); \
    *(ra) = ((u64)h0 << 32) | l0;                                              \
    *(rb) = ((u64)h1 << 32) | l1
#define V64(x) "v"((u32)(x)), "v"((u32)((x) >> 32))
#define S64(x) "s"((u32)(x)), "s"((u32)((x) >> 32))
// Input sharing the register of the first/second result: lanes stay in place,
// otherwise the round loop ends with 22 moves.
#define IN_A(x) "0"((u32)(x)), "1"((u32)((x) >> 32))
#define IN_B(x) "2"((u32)(x)), "3"((u32)((x) >> 32))

// A 96-bit value as x + y * 2^32 with x < 2^32. Its top word is at most 12 and
// MDS_DIAG high words stay below 2^32 - 13, so a0*b1 + y cannot overflow.
typedef struct {
    u64 x, y;
} Addend;

static inline Addend addend_from(Wide w) {
    Addend a;
    a.x = w.l0;
    a.y = ((u64)w.h << 32) | w.l1;
    return a;
}

static inline void rdna_sqr2(u64 a, u64 b, u64 *ra, u64 *rb) {
    RDNA_PAIR(ra, rb, PAIR_SQR("%10", "%11", "%12", "%13"), V64(a), V64(b));
}

// a*b + rc[0..1], c*d + rc[2..3]; a constant is {lo, hi}, both zero-extended
static inline void rdna_mul_add2(u64 a, u64 b, u64 c, u64 d, __constant const u64 *rc, u64 *ra, u64 *rb) {
    RDNA_PAIR(ra, rb,
              PAIR_MUL("%10", "%11", "%12", "%13", "%18", "%19", "%14", "%15", "%16", "%17", "%20", "%21"),
              V64(a), V64(b), V64(c), V64(d), "s"(rc[0]), "s"(rc[1]), "s"(rc[2]), "s"(rc[3]));
}

// x^3 and x^4 from x and x^2
static inline void rdna_cube_quad(u64 x, u64 x2, u64 *x3, u64 *x4) {
    RDNA_PAIR(x3, x4,
              PAIR_MUL_SQR("%10", "%11", "%12", "%13", "0", "0", "%12", "%13"), V64(x), V64(x2));
}

// Row products a*d + s of the internal matrix, d from MDS_DIAG.
static inline void rdna_diag2(u64 a, u64 d, Addend s, u64 b, u64 e, Addend t, u64 *ra, u64 *rb) {
    RDNA_PAIR(ra, rb,
              PAIR_MUL("%10", "%11", "%12", "%13", "%18", "%19", "%14", "%15", "%16", "%17", "%20", "%21"),
              IN_A(a), S64(d), IN_B(b), S64(e), "v"(s.x), "v"(s.y), "v"(t.x), "v"(t.y));
}

static inline void rdna_diag_sqr(u64 a, u64 d, Addend s, u64 x, u64 *r, u64 *x2) {
    RDNA_PAIR(r, x2,
              PAIR_MUL_SQR("%10", "%11", "%12", "%13", "%16", "%17", "%14", "%15"),
              IN_A(a), S64(d), V64(x), "v"(s.x), "v"(s.y));
}

static inline void rdna_diag_mul(u64 a, u64 d, Addend s, u64 x, u64 y, u64 *r, u64 *xy) {
    RDNA_PAIR(r, xy,
              PAIR_MUL("%10", "%11", "%12", "%13", "%18", "%19", "%14", "%15", "%16", "%17", "0", "0"),
              IN_A(a), S64(d), IN_B(x), V64(y), "v"(s.x), "v"(s.y));
}

static inline void rdna_ext_layer(u64 *state) {
    Wide y[12];
#pragma unroll
    for (int o = 0; o < 12; o += 4) {
        u64 x0 = state[o], x1 = state[o + 1], x2 = state[o + 2], x3 = state[o + 3];
        Wide t01 = wide_from(x0);
        wide_add(&t01, x1);
        Wide t23 = wide_from(x2);
        wide_add(&t23, x3);
        Wide a = t01;
        wide_add_wide(&a, t23);
        Wide b = a;
        wide_add(&a, x1);
        wide_add(&b, x3);
        y[o] = a;
        wide_add_wide(&y[o], t01);
        y[o + 1] = a;
        wide_add(&y[o + 1], x2);
        wide_add(&y[o + 1], x2);
        y[o + 2] = b;
        wide_add_wide(&y[o + 2], t23);
        y[o + 3] = b;
        wide_add(&y[o + 3], x0);
        wide_add(&y[o + 3], x0);
    }
#pragma unroll
    for (int k = 0; k < 4; k++) {
        Wide s = y[k];
        wide_add_wide(&s, y[k + 4]);
        wide_add_wide(&s, y[k + 8]);
#pragma unroll
        for (int i = k; i < 12; i += 4) {
            Wide w = y[i];
            wide_add_wide(&w, s);
            state[i] = ((u64)(w.l1 + w.h) << 32) | (w.l0 - w.h);
        }
    }
}

// One internal round: takes the S-boxed lane 0 and returns the new lane 0,
// S-boxed again when `sbox` is set (those products pair with lanes 2 and 3).
static inline u64 rdna_int_round(u64 *state, u64 x, u64 rc0, int sbox) {
    Wide w = wide_from(state[1]);
#pragma unroll
    for (int i = 2; i < 12; i++) {
        wide_add(&w, state[i]);
    }
    wide_add(&w, x);
    Addend s = addend_from(w);
    wide_add(&w, rc0);
    rdna_diag2(x, MDS_DIAG[0], addend_from(w), state[1], MDS_DIAG[1], s, &x, &state[1]);
    if (sbox) {
        u64 x2, x3, x4;
        rdna_diag_sqr(state[2], MDS_DIAG[2], s, x, &state[2], &x2);
        rdna_cube_quad(x, x2, &x3, &x4);
        rdna_diag_mul(state[3], MDS_DIAG[3], s, x4, x3, &state[3], &x);
    } else {
        rdna_diag2(state[2], MDS_DIAG[2], s, state[3], MDS_DIAG[3], s, &state[2], &state[3]);
    }
#pragma unroll
    for (int i = 4; i < 12; i += 2) {
        rdna_diag2(state[i], MDS_DIAG[i], s, state[i + 1], MDS_DIAG[i + 1], s, &state[i], &state[i + 1]);
    }
    return x;
}

static inline void rdna_ext_round(u64 *state, __constant const u64 *rc) {
#pragma unroll
    for (int i = 0; i < 12; i += 2) {
        u64 a = state[i], b = state[i + 1];
        u64 a2, b2, a3, b3, a4, b4;
        rdna_sqr2(a, b, &a2, &b2);
        rdna_cube_quad(a, a2, &a3, &a4);
        rdna_cube_quad(b, b2, &b3, &b4);
        rdna_mul_add2(a4, a3, b4, b3, rc + 2 * i, &state[i], &state[i + 1]);
    }
    rdna_ext_layer(state);
}

static void rdna_permute(u64 *state) {
#pragma unroll QPOW_EUNROLL
    for (int r = 0; r < 4; r++) {
        rdna_ext_round(state, RC_INITIAL_PRE[r]);
    }
    u64 x = gf64_sbox(state[0]);
#pragma unroll QPOW_IUNROLL
    for (int r = 0; r < 21; r++) {
        x = rdna_int_round(state, x, RC_INTERNAL[r + 1], 1);
    }
    state[0] = rdna_int_round(state, x, 0UL, 0);
#pragma unroll
    for (int i = 0; i < 12; i++) {
        state[i] = gf64_add(state[i], RC_TERMINAL[0][i]);
    }
#pragma unroll QPOW_EUNROLL
    for (int r = 0; r < 4; r++) {
        rdna_ext_round(state, RC_TERMINAL_PRE[r]);
    }
}
#endif

static void permute64_after_initial(u64 *state) {
#if QPOW_RDNA
    rdna_permute(state);
#else
#pragma unroll QPOW_EUNROLL
    for (int r = 0; r < 4; r++) {
#pragma unroll
        for (int i = 0; i < 12; i++) {
            state[i] = gf64_sbox(state[i]);
        }
        ext_layer64(state, RC_INITIAL[r + 1]);
    }
    u64 x = gf64_sbox(state[0]);
#pragma unroll QPOW_IUNROLL
    for (int r = 0; r < 21; r++) {
        x = gf64_sbox(int_round_p(state, x, RC_INTERNAL[r + 1]));
    }
    state[0] = int_round_p(state, x, 0UL);
#pragma unroll
    for (int i = 0; i < 12; i++) {
        state[i] = gf64_add(state[i], RC_TERMINAL[0][i]);
    }
#pragma unroll QPOW_EUNROLL
    for (int r = 0; r < 4; r++) {
#pragma unroll
        for (int i = 0; i < 12; i++) {
            state[i] = gf64_sbox(state[i]);
        }
        ext_layer64(state, RC_TERMINAL[r + 1]);
    }
#endif
}

// Two consecutive permutations from the post-initial-layer prestate: first
// finishes the nonce-absorb block, second finishes the [1,1] padding block,
// leaving the state ready for the first squeeze.
static void permute64_twice_after_initial(u64 *state) {
    for (int pass = 0; pass < 2; pass++) {
        if (pass != 0) {
            ext_layer64(state, RC_INITIAL[0]);
        }
        permute64_after_initial(state);
        if (pass == 0) {
            state[0] = gf64_add(state[0], 1UL);
            state[1] = gf64_add(state[1], 1UL);
        }
    }
}

static inline u32 bswap32(u32 v) {
    return (v >> 24) | ((v >> 8) & 0x0000FF00u) | ((v << 8) & 0x00FF0000u)
           | (v << 24);
}

// Nonce evaluation shared by the mining and debug kernels: inject the
// logical-index nonce into the prestate and run the two permutations,
// leaving `st` ready for the first squeeze.
static void inject_nonce(u64 nonce_base_low, u32 logical_index, u64 *st) {
    u64 nonce_low = nonce_base_low + (u64)logical_index;
    u64 x6 = (u64)bswap32((u32)(nonce_low >> 32));
    u64 x7 = (u64)bswap32((u32)nonce_low);
    u64 x6_2 = x6 + x6;
    u64 x6_3 = x6_2 + x6;
    u64 x6_4 = x6_2 + x6_2;
    u64 x6_6 = x6_3 + x6_3;
    u64 x7_2 = x7 + x7;
    u64 x7_3 = x7_2 + x7;
    u64 x7_4 = x7_2 + x7_2;
    u64 x7_6 = x7_3 + x7_3;
    u64 c0 = x6 + x7;
    u64 c1 = x6_3 + x7;
    u64 c2 = x6_2 + x7_3;
    u64 c3 = x6 + x7_2;
    st[0] = gf64_add(st[0], c0);
    st[1] = gf64_add(st[1], c1);
    st[2] = gf64_add(st[2], c2);
    st[3] = gf64_add(st[3], c3);
    st[4] = gf64_add(st[4], x6_2 + x7_2);
    st[5] = gf64_add(st[5], x6_6 + x7_2);
    st[6] = gf64_add(st[6], x6_4 + x7_6);
    st[7] = gf64_add(st[7], x6_2 + x7_4);
    st[8] = gf64_add(st[8], c0);
    st[9] = gf64_add(st[9], c1);
    st[10] = gf64_add(st[10], c2);
    st[11] = gf64_add(st[11], c3);
}

// Nonce evaluation shared by the mining and debug kernels: inject the
// logical-index nonce into the prestate and run the two permutations,
// leaving `st` ready for the first squeeze.
static void eval_nonce_state(__global const u32 *prestate, u64 nonce_base_low,
                             u32 logical_index, u64 *st) {
#pragma unroll
    for (int i = 0; i < 12; i++) {
        st[i] = ((u64)prestate[2 * i + 1] << 32) | (u64)prestate[2 * i];
    }
    inject_nonce(nonce_base_low, logical_index, st);
    permute64_twice_after_initial(st);
}

__kernel void qpow_mine(
    __global u32 *results,
    __global const u32 *prestate,
    __global const u32 *start_nonce,
    __global const u32 *difficulty_target,
    __global const u32 *dispatch_config) {
    u32 thread_id = get_global_id(0);
    u32 total_threads = dispatch_config[0];
    u32 nonces_per_thread = dispatch_config[1];
    u32 total_nonces = dispatch_config[2];
    if (thread_id >= total_threads) {
        return;
    }
    u32 base_index = thread_id * nonces_per_thread;

    u32 tgt_hi[8];
#pragma unroll
    for (int i = 0; i < 8; i++) {
        tgt_hi[i] = difficulty_target[8 + i];
    }
    u64 nonce_base_low = ((u64)start_nonce[1] << 32) | (u64)start_nonce[0];

    for (u32 j = 0; j < nonces_per_thread; j++) {
        u32 logical_index = base_index + j;
        if (logical_index >= total_nonces) {
            break;
        }
        u64 st[12];
        eval_nonce_state(prestate, nonce_base_low, logical_index, st);

        // First squeeze = the most significant 256 bits of the 64-byte BE
        // hash; compare them against the target high half and pay for the
        // second squeeze only on candidates (host re-verifies fully anyway).
        u32 first[8];
#pragma unroll
        for (int i = 0; i < 4; i++) {
            u64 c = gf64_canon(st[i]);
            first[2 * i] = (u32)(c & EPS64);
            first[2 * i + 1] = (u32)(c >> 32);
        }
        u32 cmp = 0u;
        for (int i = 0; i < 8; i++) {
            u32 h = bswap32(first[i]);
            u32 t = tgt_hi[7 - i];
            if (h != t) {
                cmp = (h > t) ? 1u : 2u;
                break;
            }
        }
        if (cmp == 1u) {
            continue;
        }
        // Record the candidate and keep going: no thread ever stops early, so
        // a launch always evaluates its whole rectangle. The host recomputes
        // and verifies every recorded index on the CPU.
        u32 slot = atomic_add(&results[0], 1u);
        if (slot < MAX_HITS) {
            results[1 + slot] = logical_index;
        }
    }
}

