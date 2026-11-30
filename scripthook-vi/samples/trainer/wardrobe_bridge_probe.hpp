// Xbox 1.0.2.1 wardrobe bridge, based on the VI-Patch two-handle sequence.
#pragma once
#if defined(_WIN32) && defined(_MSC_VER)
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#ifdef near
#undef near
#endif
#ifdef far
#undef far
#endif
#include <cstdint>
#include <cstring>

namespace wardrobe_probe {
struct Callback { void* context; void* invoke; void* copy; void* destroy; };
struct PlayerContext { std::uint32_t ped; std::uint32_t wardrobe; };
static_assert(sizeof(Callback) == 32);

// Result codes (no claim of a lasting visual — story can rebuild appearance):
//   0  = allocated + submitted
//  16  = cleared stale ped marker(s), then allocated + submitted (re-strip after redress)
//  1..15 / 99 = stopped early (see Apply body)
inline const char* ResultName(int result) {
    switch (result) {
    case 0: return "submitted";
    case 16: return "resubmitted-after-stale";
    case 1: return "null-ped";
    case 2: return "vtable-unmapped";
    case 3: return "bad-dos";
    case 4: return "image-stamp-mismatch";
    case 5: return "sig-mismatch";
    case 6: return "no-pool";
    case 7: return "ped-not-in-pool";
    case 8: return "bad-index";
    case 9: return "no-pool-info";
    case 10: return "alloc-a-failed";
    case 11: return "ready/bind-a-failed";
    case 12: return "entry-gen-mismatch";
    case 13: return "alloc-b-failed";
    case 14: return "ready/bind-b-failed";
    case 15: return "submit-failed";
    case 99: return "seh";
    default: return "unknown";
    }
}

// All pointers and engine calls are kept in this SEH-only function.
inline int Apply(void* ped) {
    __try {
        if (!ped) return 1;
        auto vtable = *reinterpret_cast<std::uintptr_t*>(ped);
        MEMORY_BASIC_INFORMATION mbi{};
        if (!VirtualQuery(reinterpret_cast<void*>(vtable), &mbi, sizeof(mbi))) return 2;
        auto base = reinterpret_cast<std::uintptr_t>(mbi.AllocationBase);
        auto dos = reinterpret_cast<IMAGE_DOS_HEADER*>(base);
        if (dos->e_magic != IMAGE_DOS_SIGNATURE || dos->e_lfanew <= 0 || dos->e_lfanew > 0x100000) return 3;
        auto nt = reinterpret_cast<IMAGE_NT_HEADERS64*>(base + dos->e_lfanew);
        if (nt->Signature != IMAGE_NT_SIGNATURE || nt->FileHeader.TimeDateStamp != 1794606036) return 4;
        const unsigned char allocSig[] = {0x56,0x57,0x53,0x48,0x83,0xec,0x20,0x48,0x89,0xce};
        const unsigned char applySig[] = {0x41,0x56,0x56,0x57,0x53,0x48,0x81,0xec,0x98,0,0,0};
        if (std::memcmp(reinterpret_cast<void*>(base+0x1ad8d40), allocSig, sizeof(allocSig)) ||
            std::memcmp(reinterpret_cast<void*>(base+0x27993d0), applySig, sizeof(applySig))) return 5;
        auto pool = *reinterpret_cast<std::uintptr_t*>(base+0xabb6918);
        if (!pool) return 6;
        auto first = *reinterpret_cast<std::uintptr_t*>(pool);
        auto stride = *reinterpret_cast<std::uint32_t*>(pool+8);
        auto capacity = *reinterpret_cast<std::uint32_t*>(pool+12);
        auto ptr = reinterpret_cast<std::uintptr_t>(ped);
        if (!first || !stride || ptr < first || (ptr-first)%stride) return 7;
        auto index = (ptr-first)/stride;
        if (index >= capacity || index >= 0x1ffff) return 8;
        auto info = *reinterpret_cast<std::uintptr_t*>(pool+0x28);
        if (!info) return 9;
        std::uint32_t pedHandle = static_cast<std::uint32_t>(index) |
            (*reinterpret_cast<std::uint32_t*>(info+4*index) & 0xfffe0000u);
        using Allocate = void (*)(std::uint32_t*, bool*, std::uint8_t);
        using Ready = bool (*)(std::uint32_t);
        using Bind = bool (*)(void*, std::uint32_t, std::uint8_t);
        using Release = void (*)(std::uint32_t);
        using Submit = bool (*)(std::uint32_t, std::uint8_t, const Callback*, const Callback*);
        auto allocate = reinterpret_cast<Allocate>(base+0x1ad8d40);
        auto ready = reinterpret_cast<Ready>(base+0x1aab2b0);
        auto bind = reinterpret_cast<Bind>(base+0x1ad8e10);
        auto release = reinterpret_cast<Release>(base+0x1ad8a70);
        auto submit = reinterpret_cast<Submit>(base+0x27993d0);
        auto entries = base+0x78a34d8;
        auto n = *reinterpret_cast<std::uint32_t*>(base+0x78a34d4);
        if (n > 65535) return 12;
        auto marker = static_cast<std::uint8_t>(0x80 | (index & 0x7f));

        // Prior build returned 0 here ("already marked") and never re-submitted.
        // Story outdoor rebuild can redress while the marker remains → button looked
        // successful (result=0) but did nothing. Clear our marker only (no release —
        // avoid touching engine-owned handle lifetime) and always submit again.
        int stale = 0;
        for (std::uint32_t i = 0; i < n; ++i) {
            auto e = entries + i * 0x80;
            if (*reinterpret_cast<std::uint8_t*>(e + 0x7a) == 1 &&
                *reinterpret_cast<std::uint8_t*>(e + 0x7d) == 0 &&
                *reinterpret_cast<std::uint8_t*>(e + 0x60) == marker) {
                *reinterpret_cast<std::uint8_t*>(e + 0x60) = 0;
                ++stale;
            }
        }

        std::uint32_t a = 0xffff, b = 0xffff;
        bool reusedA = false, reusedB = false;
        allocate(&a, &reusedA, 2);
        if ((a & 0xffff) == 0xffff) return 10;
        if (!ready(a) || !bind(ped, a, 2)) { if (!reusedA) release(a); return 11; }
        auto ai = a & 0xffff;
        if (ai >= n || *reinterpret_cast<std::uint16_t*>(entries + ai * 0x80 + 0x78) != (a >> 16)) {
            if (!reusedA) release(a); return 12;
        }
        *reinterpret_cast<std::uint8_t*>(entries + ai * 0x80 + 0x60) = marker;
        allocate(&b, &reusedB, 2);
        if ((b & 0xffff) == 0xffff) { if (!reusedA) release(a); return 13; }
        if (!ready(b) || !bind(ped, b, 0)) {
            if (!reusedB) release(b); if (!reusedA) release(a); return 14;
        }
        PlayerContext context{pedHandle, b};
        Callback cb1{&context, reinterpret_cast<void*>(base + 0x2799230),
                     reinterpret_cast<void*>(base + 0x236c450), reinterpret_cast<void*>(base + 0x4380)};
        Callback cb2{&b, reinterpret_cast<void*>(base + 0x2799220),
                     reinterpret_cast<void*>(base + 0x13b41f0), reinterpret_cast<void*>(base + 0x4380)};
        if (!submit(b, 1, &cb1, &cb2)) {
            if (!reusedB) release(b); if (!reusedA) release(a); return 15;
        }
        return stale ? 16 : 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) { return 99; }
}
} // namespace wardrobe_probe
#endif
