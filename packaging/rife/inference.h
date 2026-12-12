#pragma once

#include "yuv.h"

#include <array>
#include <cstdio>
#include <memory>

namespace ncnn {
class VulkanDevice;
}

namespace furami {

const ncnn::VulkanDevice* select_device(const std::array<uint8_t, 16>& uuid);

enum class LoadResult { Ready, InvalidModel, UnsupportedGpu };

class Inference {
public:
    Inference(const ncnn::VulkanDevice& gpu, Layout layout);
    ~Inference();
    LoadResult load(std::FILE* param, std::FILE* model);
    bool interpolate(const uint8_t* a, const uint8_t* b,
                     const std::array<uint8_t*, 3>& output, int multiplier);

private:
    struct Impl;
    std::unique_ptr<Impl> impl_;
};

} // namespace furami
