#include "yuv.h"

#include <algorithm>
#include <cmath>

namespace furami {
namespace {

// A source larger than the pinned 1280x720 budget is scaled down and never
// upscaled; a smaller source keeps its own dimensions.
Size inference_size(Size input) {
    if (input.width <= 1280 && input.height <= 720)
        return input;
    const int64_t by_width = (int64_t(input.height) * 1280 / input.width) & ~INT64_C(1);
    if (by_width <= 720)
        return {1280, std::max(2, int(by_width))};
    return {std::max(2, int(int64_t(input.width) * 720 / input.height) & ~1), 720};
}

inline uint8_t clamp_u8(int v) {
    return static_cast<uint8_t>(v < 0 ? 0 : (v > 255 ? 255 : v));
}

inline uint8_t clamp_range(int v, int lo, int hi) {
    return static_cast<uint8_t>(v < lo ? lo : (v > hi ? hi : v));
}

void downscale2x_centered(const uint8_t* __restrict src, int aw, int bh, uint8_t* __restrict dst, int bw) {
    for (int row = 0; row < bh; ++row) {
        const uint8_t* s0 = src + std::size_t(2 * row) * aw;
        const uint8_t* s1 = s0 + aw;
        uint8_t* d = dst + std::size_t(row) * bw;
        for (int col = 0; col < bw; ++col) {
            const int x = 2 * col;
            d[col] = static_cast<uint8_t>((s0[x] + s0[x + 1] + s1[x] + s1[x + 1] + 2) >> 2);
        }
    }
}

void downscale2x_left(const uint8_t* __restrict src, int aw, int bh, uint8_t* __restrict dst, int bw) {
    for (int row = 0; row < bh; ++row) {
        const uint8_t* s0 = src + std::size_t(2 * row) * aw;
        const uint8_t* s1 = s0 + aw;
        uint8_t* d = dst + std::size_t(row) * bw;
        for (int col = 0; col < bw; ++col) {
            const int x = 2 * col;
            const int a0 = s0[x] * 3 + s0[x + 1];
            const int a1 = s1[x] * 3 + s1[x + 1];
            d[col] = static_cast<uint8_t>((a0 + a1 + 4) >> 3);
        }
    }
}

void upscale2x_centered(const uint8_t* __restrict src, int aw, int ah,
                        uint8_t* __restrict dst, int bw, int bh,
                        std::vector<uint16_t>& r0, std::vector<uint16_t>& r1) {
    auto hrow = [&](int sy, uint16_t* __restrict out) {
        const uint8_t* s = src + std::size_t(sy) * aw;
        out[0] = static_cast<uint16_t>(s[0] * 4);
        if (aw > 1) {
            out[1] = static_cast<uint16_t>(s[0] * 3 + s[1]);
            for (int j = 1; j < aw - 1; ++j) {
                const int c = s[j] * 3;
                out[2 * j] = static_cast<uint16_t>(c + s[j - 1]);
                out[2 * j + 1] = static_cast<uint16_t>(c + s[j + 1]);
            }
            out[2 * (aw - 1)] = static_cast<uint16_t>(s[aw - 2] + s[aw - 1] * 3);
            out[2 * (aw - 1) + 1] = static_cast<uint16_t>(s[aw - 1] * 4);
        } else {
            out[1] = out[0];
        }
    };
    hrow(0, r0.data());
    for (int c = 0; c < bw; ++c)
        dst[c] = static_cast<uint8_t>((r0[c] + 2) >> 2);
    uint16_t* prev = r0.data();
    uint16_t* curr = r1.data();
    for (int j = 1; j < ah; ++j) {
        hrow(j, curr);
        uint8_t* d_up = dst + std::size_t(2 * j - 1) * bw;
        uint8_t* d_dn = d_up + bw;
        for (int c = 0; c < bw; ++c) {
            const int p = prev[c], q = curr[c];
            d_up[c] = static_cast<uint8_t>((p * 3 + q + 8) >> 4);
            d_dn[c] = static_cast<uint8_t>((p + q * 3 + 8) >> 4);
        }
        std::swap(prev, curr);
    }
    uint8_t* last = dst + std::size_t(bh - 1) * bw;
    for (int c = 0; c < bw; ++c)
        last[c] = static_cast<uint8_t>((prev[c] + 2) >> 2);
}

void upscale2x_left(const uint8_t* __restrict src, int aw, int ah,
                    uint8_t* __restrict dst, int bw, int bh,
                    std::vector<uint16_t>& r0, std::vector<uint16_t>& r1) {
    auto hrow = [&](int sy, uint16_t* __restrict out) {
        const uint8_t* s = src + std::size_t(sy) * aw;
        out[0] = static_cast<uint16_t>(s[0] * 8);
        if (aw > 1) {
            out[1] = static_cast<uint16_t>(s[0] * 5 + s[1] * 3);
            for (int j = 1; j < aw - 1; ++j) {
                out[2 * j] = static_cast<uint16_t>(s[j - 1] + s[j] * 7);
                out[2 * j + 1] = static_cast<uint16_t>(s[j] * 5 + s[j + 1] * 3);
            }
            out[2 * (aw - 1)] = static_cast<uint16_t>(s[aw - 2] + s[aw - 1] * 7);
            out[2 * (aw - 1) + 1] = static_cast<uint16_t>(s[aw - 1] * 8);
        } else {
            out[1] = out[0];
        }
    };
    hrow(0, r0.data());
    for (int c = 0; c < bw; ++c)
        dst[c] = static_cast<uint8_t>((r0[c] + 4) >> 3);
    uint16_t* prev = r0.data();
    uint16_t* curr = r1.data();
    for (int j = 1; j < ah; ++j) {
        hrow(j, curr);
        uint8_t* d_up = dst + std::size_t(2 * j - 1) * bw;
        uint8_t* d_dn = d_up + bw;
        for (int c = 0; c < bw; ++c) {
            const int p = prev[c], q = curr[c];
            d_up[c] = static_cast<uint8_t>((p * 3 + q + 16) >> 5);
            d_dn[c] = static_cast<uint8_t>((p + q * 3 + 16) >> 5);
        }
        std::swap(prev, curr);
    }
    uint8_t* last = dst + std::size_t(bh - 1) * bw;
    for (int c = 0; c < bw; ++c)
        last[c] = static_cast<uint8_t>((prev[c] + 4) >> 3);
}

template <typename Tap>
void resize_plane(const uint8_t* __restrict src, int aw, int ah,
                  uint8_t* __restrict dst, int bw, int bh,
                  double offset_x, double offset_y,
                  std::vector<Tap>& x_taps,
                  std::vector<uint16_t>& row0, std::vector<uint16_t>& row1) {
    if (aw == bw * 2 && ah == bh * 2 && offset_y == 0.5) {
        if (offset_x == 0.5) {
            downscale2x_centered(src, aw, bh, dst, bw);
            return;
        }
        if (offset_x == 0.25) {
            downscale2x_left(src, aw, bh, dst, bw);
            return;
        }
    }
    if (bw == aw * 2 && bh == ah * 2 && offset_y == 0.5) {
        if (offset_x == 0.5) {
            upscale2x_centered(src, aw, ah, dst, bw, bh, row0, row1);
            return;
        }
        if (offset_x == 0.25) {
            upscale2x_left(src, aw, ah, dst, bw, bh, row0, row1);
            return;
        }
    }

    const double dx = double(aw) / bw;
    const double bias_x = offset_x * (dx - 1.0);
    const double max_x = double(aw - 1);
    for (int col = 0; col < bw; ++col) {
        const double coord = std::clamp(col * dx + bias_x, 0.0, max_x);
        const int lo = int(coord);
        const int hi = lo + 1 < aw ? lo + 1 : aw - 1;
        const int w1 = int(std::lround((coord - lo) * 256.0));
        x_taps[col] = {lo, hi, static_cast<uint16_t>(256 - w1), static_cast<uint16_t>(w1)};
    }
    auto filter_row = [&](int sy, uint16_t* __restrict out) {
        const uint8_t* s = src + std::size_t(sy) * aw;
        const Tap* xt = x_taps.data();
        for (int col = 0; col < bw; ++col)
            out[col] = static_cast<uint16_t>(s[xt[col].lo] * xt[col].w0 + s[xt[col].hi] * xt[col].w1);
    };
    int cached0 = -1, cached1 = -1;
    const double dy = double(ah) / bh;
    const double bias_y = offset_y * (dy - 1.0);
    const double max_y = double(ah - 1);
    for (int row = 0; row < bh; ++row) {
        const double coord = std::clamp(row * dy + bias_y, 0.0, max_y);
        const int y0 = int(coord);
        const int y1 = y0 + 1 < ah ? y0 + 1 : ah - 1;
        const uint32_t wy1 = static_cast<uint32_t>(std::lround((coord - y0) * 256.0));
        const uint32_t wy0 = 256 - wy1;
        uint16_t* b0;
        uint16_t* b1;
        if (y0 == cached0) {
            b0 = row0.data();
        } else if (y0 == cached1) {
            b0 = row1.data();
        } else if (cached1 != y1) {
            filter_row(y0, row1.data());
            cached1 = y0;
            b0 = row1.data();
        } else {
            filter_row(y0, row0.data());
            cached0 = y0;
            b0 = row0.data();
        }
        if (y1 == y0) {
            b1 = b0;
        } else if (y1 == cached0) {
            b1 = row0.data();
        } else if (y1 == cached1) {
            b1 = row1.data();
        } else if (b0 == row0.data()) {
            filter_row(y1, row1.data());
            cached1 = y1;
            b1 = row1.data();
        } else {
            filter_row(y1, row0.data());
            cached0 = y1;
            b1 = row0.data();
        }
        uint8_t* d = dst + std::size_t(row) * bw;
        if (wy1 == 0) {
            for (int col = 0; col < bw; ++col)
                d[col] = static_cast<uint8_t>((b0[col] + 128) >> 8);
        } else {
            for (int col = 0; col < bw; ++col)
                d[col] = static_cast<uint8_t>((b0[col] * wy0 + b1[col] * wy1 + 32768) >> 16);
        }
    }
}

template <typename Tap>
void resize_planes(const uint8_t* source, Layout from, uint8_t* dest, Layout to,
                   std::vector<Tap>& x_taps,
                   std::vector<uint16_t>& row0, std::vector<uint16_t>& row1) {
    const auto a = from.size;
    const auto b = to.size;
    resize_plane(source, a.width, a.height, dest, b.width, b.height, 0.5, 0.5, x_taps, row0, row1);
    source += a.pixels();
    dest += b.pixels();
    const int aw = a.width / 2, ah = a.height / from.chroma_rows;
    const int bw = b.width / 2, bh = b.height / to.chroma_rows;
    // A dest chroma cell covers 2 source luma columns/rows and is sited at
    // luma center 0.5 + chroma/256 inside it. Bilinear plane resampling maps
    // a dest cell x to source cell x * ratio + offset(ratio, siting), with
    // offset (1/4 + chroma_x/512) for x and (1/2 + chroma_y/256)/rows for y.
    const double offset_x = 0.25 + from.chroma_x / 512.0;
    const double offset_y = (0.5 + from.chroma_y / 256.0) / from.chroma_rows;
    const std::size_t a_chroma = std::size_t(aw) * ah;
    const std::size_t b_chroma = std::size_t(bw) * bh;
    resize_plane(source, aw, ah, dest, bw, bh, offset_x, offset_y, x_taps, row0, row1);
    resize_plane(source + a_chroma, aw, ah, dest + b_chroma, bw, bh, offset_x, offset_y, x_taps, row0, row1);
}

void to_rgb(const uint8_t* __restrict source, Layout layout, uint8_t* __restrict rgb,
            std::vector<int16_t>& u_line, std::vector<int16_t>& v_line) {
    const double kr = layout.bt709 ? 0.2126 : 0.299;
    const double kb = layout.bt709 ? 0.0722 : 0.114;
    const double kg = 1.0 - kr - kb;
    const int y0 = layout.full_range ? 0 : 16;
    const int y1 = layout.full_range ? 255 : 235;
    const int c0 = y0;
    const int c1 = layout.full_range ? 255 : 240;
    const double yl = 255.0 / (y1 - y0), cl = 255.0 / (c1 - c0);
    const double red = 2.0 * (1.0 - kr) * cl, blue = 2.0 * (1.0 - kb) * cl;
    const double gu = -kb * blue / kg, gv = -kr * red / kg;

    const int32_t c_y = static_cast<int32_t>(std::lround(yl * 16384.0));
    const int32_t c_rv = static_cast<int32_t>(std::lround(red * 1024.0));
    const int32_t c_gu = static_cast<int32_t>(std::lround(gu * 1024.0));
    const int32_t c_gv = static_cast<int32_t>(std::lround(gv * 1024.0));
    const int32_t c_bu = static_cast<int32_t>(std::lround(blue * 1024.0));

    const int width = layout.size.width;
    const int height = layout.size.height;
    const int cw = width / 2, ch = height / layout.chroma_rows;
    const uint8_t* u_plane = source + layout.size.pixels();
    const uint8_t* v_plane = u_plane + std::size_t(cw) * ch;
    const double shift_y = layout.chroma_y / 256.0;
    const bool center_x = layout.chroma_x == 128;

    for (int row = 0; row < height; ++row) {
        const double cy = std::clamp((row - shift_y) / layout.chroma_rows, 0.0, double(ch - 1));
        const int y_lo = int(cy);
        const int y_hi = y_lo + 1 < ch ? y_lo + 1 : ch - 1;
        const int wy1 = int(std::lround((cy - y_lo) * 4.0));
        const int wy0 = 4 - wy1;
        const uint8_t* u0 = u_plane + std::size_t(y_lo) * cw;
        const uint8_t* u1 = u_plane + std::size_t(y_hi) * cw;
        const uint8_t* v0 = v_plane + std::size_t(y_lo) * cw;
        const uint8_t* v1 = v_plane + std::size_t(y_hi) * cw;
        int16_t* ul = u_line.data();
        int16_t* vl = v_line.data();
        if (wy1 == 0) {
            for (int j = 0; j < cw; ++j) {
                ul[j] = static_cast<int16_t>((int(u0[j]) - 128) * 4);
                vl[j] = static_cast<int16_t>((int(v0[j]) - 128) * 4);
            }
        } else {
            for (int j = 0; j < cw; ++j) {
                ul[j] = static_cast<int16_t>(u0[j] * wy0 + u1[j] * wy1 - 512);
                vl[j] = static_cast<int16_t>(v0[j] * wy0 + v1[j] * wy1 - 512);
            }
        }
        const uint8_t* y_row = source + std::size_t(row) * width;
        uint8_t* out = rgb + std::size_t(row) * width * 3;
        if (!center_x) {
            for (int j = 0; j < cw; ++j) {
                const int jn = j + 1 < cw ? j + 1 : cw - 1;
                const int32_t cb0 = ul[j] * 4, cr0 = vl[j] * 4;
                const int32_t yy0 = (int(y_row[2 * j]) - y0) * c_y + 8192;
                out[6 * j + 0] = clamp_u8((yy0 + c_rv * cr0) >> 14);
                out[6 * j + 1] = clamp_u8((yy0 + c_gu * cb0 + c_gv * cr0) >> 14);
                out[6 * j + 2] = clamp_u8((yy0 + c_bu * cb0) >> 14);

                const int32_t cb1 = (ul[j] + ul[jn]) * 2, cr1 = (vl[j] + vl[jn]) * 2;
                const int32_t yy1 = (int(y_row[2 * j + 1]) - y0) * c_y + 8192;
                out[6 * j + 3] = clamp_u8((yy1 + c_rv * cr1) >> 14);
                out[6 * j + 4] = clamp_u8((yy1 + c_gu * cb1 + c_gv * cr1) >> 14);
                out[6 * j + 5] = clamp_u8((yy1 + c_bu * cb1) >> 14);
            }
        } else {
            for (int j = 0; j < cw; ++j) {
                const int jp = j > 0 ? j - 1 : 0;
                const int jn = j + 1 < cw ? j + 1 : cw - 1;
                const int32_t cb0 = ul[jp] + ul[j] * 3, cr0 = vl[jp] + vl[j] * 3;
                const int32_t yy0 = (int(y_row[2 * j]) - y0) * c_y + 8192;
                out[6 * j + 0] = clamp_u8((yy0 + c_rv * cr0) >> 14);
                out[6 * j + 1] = clamp_u8((yy0 + c_gu * cb0 + c_gv * cr0) >> 14);
                out[6 * j + 2] = clamp_u8((yy0 + c_bu * cb0) >> 14);

                const int32_t cb1 = ul[j] * 3 + ul[jn], cr1 = vl[j] * 3 + vl[jn];
                const int32_t yy1 = (int(y_row[2 * j + 1]) - y0) * c_y + 8192;
                out[6 * j + 3] = clamp_u8((yy1 + c_rv * cr1) >> 14);
                out[6 * j + 4] = clamp_u8((yy1 + c_gu * cb1 + c_gv * cr1) >> 14);
                out[6 * j + 5] = clamp_u8((yy1 + c_bu * cb1) >> 14);
            }
        }
    }
}

void to_yuv(const uint8_t* __restrict rgb, Layout layout, uint8_t* __restrict dest) {
    const double kr = layout.bt709 ? 0.2126 : 0.299;
    const double kb = layout.bt709 ? 0.0722 : 0.114;
    const double kg = 1.0 - kr - kb;
    const int y0 = layout.full_range ? 0 : 16;
    const int y1 = layout.full_range ? 255 : 235;
    const int c0 = y0;
    const int c1 = layout.full_range ? 255 : 240;
    const double yl = (y1 - y0) / 255.0, cl = (c1 - c0) / 255.0;
    const int width = layout.size.width;
    const int height = layout.size.height;
    const int x_count = layout.chroma_x == 128 ? 2 : 1;
    const int y_count = layout.chroma_y == 128 ? 2 : 1;
    const int y_first = layout.chroma_y == 256 ? 1 : 0;
    const double scale_u = cl / (x_count * y_count * 2.0 * (1.0 - kb));
    const double scale_v = cl / (x_count * y_count * 2.0 * (1.0 - kr));

    const int32_t yr = static_cast<int32_t>(std::lround(yl * kr * 32768.0));
    const int32_t yg = static_cast<int32_t>(std::lround(yl * kg * 32768.0));
    const int32_t yb = static_cast<int32_t>(std::lround(yl * kb * 32768.0));
    const int32_t y_bias = (y0 << 15) + 16384;

    const int32_t ur = static_cast<int32_t>(std::lround(-kr * scale_u * 32768.0));
    const int32_t ug = static_cast<int32_t>(std::lround(-kg * scale_u * 32768.0));
    const int32_t ub = static_cast<int32_t>(std::lround((1.0 - kb) * scale_u * 32768.0));
    const int32_t vr = static_cast<int32_t>(std::lround((1.0 - kr) * scale_v * 32768.0));
    const int32_t vg = static_cast<int32_t>(std::lround(-kg * scale_v * 32768.0));
    const int32_t vb = static_cast<int32_t>(std::lround(-kb * scale_v * 32768.0));
    const int32_t c_bias = (128 << 15) + 16384;

    uint8_t* u = dest + layout.size.pixels();
    uint8_t* v = u + (layout.bytes() - layout.size.pixels()) / 2;

    if (layout.chroma_rows == 2) {
        for (int row = 0; row < height; row += 2) {
            const uint8_t* p0 = rgb + std::size_t(row) * width * 3;
            const uint8_t* p1 = p0 + std::size_t(width) * 3;
            uint8_t* d0 = dest + std::size_t(row) * width;
            uint8_t* d1 = d0 + width;
            for (int col = 0; col < width; col += 2) {
                const int r00 = p0[0], g00 = p0[1], b00 = p0[2];
                const int r01 = p0[3], g01 = p0[4], b01 = p0[5];
                const int r10 = p1[0], g10 = p1[1], b10 = p1[2];
                const int r11 = p1[3], g11 = p1[4], b11 = p1[5];
                d0[col] = clamp_range((yr * r00 + yg * g00 + yb * b00 + y_bias) >> 15, y0, y1);
                d0[col + 1] = clamp_range((yr * r01 + yg * g01 + yb * b01 + y_bias) >> 15, y0, y1);
                d1[col] = clamp_range((yr * r10 + yg * g10 + yb * b10 + y_bias) >> 15, y0, y1);
                d1[col + 1] = clamp_range((yr * r11 + yg * g11 + yb * b11 + y_bias) >> 15, y0, y1);
                int sr, sg, sb;
                if (y_count == 2) {
                    if (x_count == 2) {
                        sr = r00 + r01 + r10 + r11;
                        sg = g00 + g01 + g10 + g11;
                        sb = b00 + b01 + b10 + b11;
                    } else {
                        sr = r00 + r10;
                        sg = g00 + g10;
                        sb = b00 + b10;
                    }
                } else if (y_first == 1) {
                    if (x_count == 2) {
                        sr = r10 + r11;
                        sg = g10 + g11;
                        sb = b10 + b11;
                    } else {
                        sr = r10;
                        sg = g10;
                        sb = b10;
                    }
                } else if (x_count == 2) {
                    sr = r00 + r01;
                    sg = g00 + g01;
                    sb = b00 + b01;
                } else {
                    sr = r00;
                    sg = g00;
                    sb = b00;
                }
                *u++ = clamp_range((ur * sr + ug * sg + ub * sb + c_bias) >> 15, c0, c1);
                *v++ = clamp_range((vr * sr + vg * sg + vb * sb + c_bias) >> 15, c0, c1);
                p0 += 6;
                p1 += 6;
            }
        }
    } else {
        for (int row = 0; row < height; ++row) {
            const uint8_t* p0 = rgb + std::size_t(row) * width * 3;
            uint8_t* d0 = dest + std::size_t(row) * width;
            for (int col = 0; col < width; col += 2) {
                const int r00 = p0[0], g00 = p0[1], b00 = p0[2];
                const int r01 = p0[3], g01 = p0[4], b01 = p0[5];
                d0[col] = clamp_range((yr * r00 + yg * g00 + yb * b00 + y_bias) >> 15, y0, y1);
                d0[col + 1] = clamp_range((yr * r01 + yg * g01 + yb * b01 + y_bias) >> 15, y0, y1);
                const int sr = x_count == 2 ? r00 + r01 : r00;
                const int sg = x_count == 2 ? g00 + g01 : g00;
                const int sb = x_count == 2 ? b00 + b01 : b00;
                *u++ = clamp_range((ur * sr + ug * sg + ub * sb + c_bias) >> 15, c0, c1);
                *v++ = clamp_range((vr * sr + vg * sg + vb * sb + c_bias) >> 15, c0, c1);
                p0 += 6;
            }
        }
    }
}

} // namespace

YuvRgb::YuvRgb(Layout wire) : wire_(wire), small_(wire) {
    small_.size = furami::inference_size(wire.size);
    u_line_.resize(small_.size.width / 2);
    v_line_.resize(small_.size.width / 2);
    if (!(wire_.size == small_.size)) {
        scratch_.resize(small_.bytes());
        const int max_width = std::max(wire_.size.width, small_.size.width);
        x_taps_.resize(max_width);
        row0_.resize(max_width);
        row1_.resize(max_width);
    }
}

void YuvRgb::input(const uint8_t* source, uint8_t* rgb) {
    if (!scratch_.empty()) {
        resize_planes(source, wire_, scratch_.data(), small_, x_taps_, row0_, row1_);
        source = scratch_.data();
    }
    to_rgb(source, small_, rgb, u_line_, v_line_);
}

void YuvRgb::output(const uint8_t* rgb, uint8_t* dest) {
    if (scratch_.empty()) {
        to_yuv(rgb, small_, dest);
    } else {
        to_yuv(rgb, small_, scratch_.data());
        resize_planes(scratch_.data(), small_, dest, wire_, x_taps_, row0_, row1_);
    }
}

} // namespace furami
