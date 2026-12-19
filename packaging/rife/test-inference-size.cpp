// Standalone CPU test. See README.md for the build command.
#include "yuv.h"

#include <cstdio>
#include <cstdlib>

using furami::InferenceProfile;
using furami::Size;

static void check(Size capture, Size expected, InferenceProfile profile = InferenceProfile::Legacy) {
    furami::YuvRgb converter({capture, 2, true, false, 128, 128, profile});
    const Size actual = converter.inference_size();
    if (!(actual == expected)) {
        std::fprintf(stderr, "%dx%d: expected %dx%d, got %dx%d\n", capture.width, capture.height,
                     expected.width, expected.height, actual.width, actual.height);
        std::exit(1);
    }
}

int main() {
    unsetenv("FURAMI_RIFE_PERFORMANCE");
    check({1920, 1080}, {1280, 720});
    check({960, 540}, {960, 540});

    setenv("FURAMI_RIFE_PERFORMANCE", "1", 1);
    check({1920, 1080}, {640, 360});
    check({2560, 1440}, {640, 360});
    check({640, 480}, {480, 360});
    check({2560, 1080}, {640, 270});
    check({1080, 1920}, {202, 360});
    check({320, 180}, {320, 180});

    check({1920, 1080}, {1280, 720}, InferenceProfile::Normal);
    check({1920, 1080}, {854, 480}, InferenceProfile::Performance);
    check({1080, 1920}, {270, 480}, InferenceProfile::Performance);
    check({640, 480}, {640, 480}, InferenceProfile::Performance);
    check({1920, 1080}, {640, 360}); // Explicit profiles leave legacy selection intact.

    setenv("FURAMI_RIFE_PERFORMANCE", "480", 1);
    check({1920, 1080}, {854, 480});
    check({2560, 1440}, {854, 480});
    check({1080, 1920}, {270, 480});
    check({640, 480}, {640, 480});
    check({960, 540}, {960, 540}, InferenceProfile::Normal);

    for (const char* value : {"0", "", "10", "true", "480p"}) {
        setenv("FURAMI_RIFE_PERFORMANCE", value, 1);
        check({1920, 1080}, {1280, 720});
    }
}
