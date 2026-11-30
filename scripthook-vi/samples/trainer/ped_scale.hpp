// Ped size by the entity matrix (Xbox 1.0.2.1). GTA VI has no ped-scale native, and the game rewrites a ped's
// matrix from its position and heading as it moves, so the size has to be written again every frame: the trainer's
// script tick is the one place that runs each frame (VIper's hook runs only a few times a second, which let the game's
// own matrix through as soon as the ped moved; seen in game).
//
// The rows are the entity's right, forward and up vectors at +0x40, +0x50, +0x60 (VIper's layout `entity::RIGHT` /
// `FORWARD` / `UP`); each is normalised and given length `s`, so it never compounds.
#pragma once
#if defined(_WIN32) && defined(_MSC_VER)
#include <cmath>

namespace ped_scale {
inline bool Apply(void* entity, float s) {
    if (!entity || !(s > 0.05f && s < 10.0f)) return false;
    __try {
        auto* base = reinterpret_cast<float*>(reinterpret_cast<char*>(entity) + 0x40);
        for (int r = 0; r < 3; ++r) {
            float* v = base + r * 4;
            const float l = std::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
            if (!(l > 1e-4f && l < 100.0f)) continue;
            const float k = s / l;
            v[0] *= k;
            v[1] *= k;
            v[2] *= k;
        }
        return true;
    } __except (EXCEPTION_EXECUTE_HANDLER) { return false; }
}
}  // namespace ped_scale
#endif
