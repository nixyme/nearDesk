// Observe the in-band counter on the composited Windows desktop. Only three
// scanlines of the selected marker are read back and no image is saved.
// cl /EHsc /std:c++17 visible_frame.cpp d3d11.lib dxgi.lib
// Open 确定性测试页.html?present on the source. On each endpoint pass the visible
// canvas bounds in physical desktop pixels (at 1:1 fullscreen: 8 8 288 24).
#define NOMINMAX
#include <windows.h>
#include <d3d11.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
#include <array>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <stdexcept>
#include <string>
#include <vector>

using Microsoft::WRL::ComPtr;

static void check(HRESULT hr, const char* operation) {
    if (FAILED(hr)) throw std::runtime_error(std::string(operation) + ": " + std::to_string(hr));
}

struct Pixel { uint8_t b, g, r, a; };
constexpr int counter_bits = 24;

static int decode(const uint8_t* data, size_t pitch, int width) {
    auto sample = [&](int row, int x) {
        return reinterpret_cast<const Pixel*>(data + row * pitch)[x];
    };
    const auto red = sample(0, width / 4), green = sample(0, 3 * width / 4);
    if (red.r < 160 || red.g > 96 || red.b > 96 ||
        green.g < 160 || green.r > 96 || green.b > 96) return -1;
    auto level = [](Pixel p) {
        if (p.r < 65 && p.g < 65 && p.b < 65) return 0;
        if (p.r > 190 && p.g > 190 && p.b > 190) return 1;
        return -1;
    };
    int frame = 0;
    for (int i = 0; i < counter_bits; ++i) {
        const int x = (2 * i + 1) * width / (2 * counter_bits);
        const int bit = level(sample(1, x));
        if (bit < 0 || level(sample(2, x)) != 1 - bit) return -1;
        frame = 2 * frame + bit;
    }
    return frame;
}

static int self_test() {
    constexpr int width = 288, pitch = 300;
    std::array<Pixel, pitch * 3> data{};
    data[width / 4].r = 255;
    data[3 * width / 4].g = 255;
    auto observed = [&] { return decode(reinterpret_cast<const uint8_t*>(data.data()), pitch * 4, width); };
    auto draw = [&](int n) {
        for (int x = 0; x < width; ++x) {
            uint8_t bit = n & (1 << (counter_bits - 1 - x * counter_bits / width)) ? 255 : 0;
            data[pitch + x] = {bit, bit, bit, 255};
            bit = 255 - bit;
            data[2 * pitch + x] = {bit, bit, bit, 255};
        }
    };
    for (int n = 0; n <= 4096; ++n) {
        draw(n);
        if (observed() != n) return 1;
    }
    for (int bit = 0; bit < counter_bits; ++bit) {
        const int n = 1 << bit;
        draw(n);
        if (observed() != n) return 1;
    }
    const int first = width / (2 * counter_bits);
    data[2 * pitch + first] = data[pitch + first];
    if (observed() >= 0) return 1;
    draw(0);
    data[width / 4] = {};
    if (observed() >= 0) return 1;
    std::puts("24-bit counters, carry at 4096, invalid complement and obscured marker passed");
    return 0;
}

static int observe(IDXGIAdapter1* adapter, IDXGIOutput* output, int x, int y, int w, int h, int seconds) {
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    check(D3D11CreateDevice(adapter, D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0, nullptr, 0,
        D3D11_SDK_VERSION, &device, nullptr, &context), "D3D11CreateDevice");
    ComPtr<IDXGIOutput1> output1;
    check(output->QueryInterface(IID_PPV_ARGS(&output1)), "IDXGIOutput1");
    ComPtr<IDXGIOutputDuplication> duplication;
    check(output1->DuplicateOutput(device.Get(), &duplication), "DuplicateOutput");
    DXGI_OUTDUPL_DESC output_desc{};
    duplication->GetDesc(&output_desc);
    if (output_desc.Rotation != DXGI_MODE_ROTATION_IDENTITY &&
        output_desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED) throw std::runtime_error("rotated output");
    D3D11_TEXTURE2D_DESC desc{};
    desc.Width = w; desc.Height = 3; desc.ArraySize = desc.MipLevels = desc.SampleDesc.Count = 1;
    desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    desc.Usage = D3D11_USAGE_STAGING;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    ComPtr<ID3D11Texture2D> lines;
    check(device->CreateTexture2D(&desc, nullptr, &lines), "staging texture");
    LARGE_INTEGER hz;
    if (!QueryPerformanceFrequency(&hz)) throw std::runtime_error("QPC unavailable");
    int previous = -1, samples = 0;
    const auto end = std::chrono::steady_clock::now() + std::chrono::seconds(seconds);
    while (std::chrono::steady_clock::now() < end) {
        DXGI_OUTDUPL_FRAME_INFO info{};
        ComPtr<IDXGIResource> resource;
        HRESULT hr = duplication->AcquireNextFrame(250, &info, &resource);
        if (hr == DXGI_ERROR_WAIT_TIMEOUT) continue;
        check(hr, "AcquireNextFrame");
        if (!info.LastPresentTime.QuadPart) { check(duplication->ReleaseFrame(), "ReleaseFrame"); continue; }
        ComPtr<ID3D11Texture2D> frame;
        check(resource.As(&frame), "desktop texture");
        const int rows[] = {y + h / 12, y + 3 * h / 8, y + 3 * h / 4};
        for (UINT row = 0; row < 3; ++row) {
            const auto top = static_cast<UINT>(rows[row]);
            D3D11_BOX box{static_cast<UINT>(x), top, 0, static_cast<UINT>(x + w), top + 1, 1};
            context->CopySubresourceRegion(lines.Get(), 0, 0, row, 0, frame.Get(), 0, &box);
        }
        check(duplication->ReleaseFrame(), "ReleaseFrame");
        D3D11_MAPPED_SUBRESOURCE mapped{};
        check(context->Map(lines.Get(), 0, D3D11_MAP_READ, 0, &mapped), "Map");
        int id = decode(static_cast<const uint8_t*>(mapped.pData), mapped.RowPitch, w);
        context->Unmap(lines.Get(), 0);
        if (id >= 0 && id != previous) {
            LARGE_INTEGER before, after;
            FILETIME utc;
            QueryPerformanceCounter(&before);
            GetSystemTimePreciseAsFileTime(&utc);
            QueryPerformanceCounter(&after);
            const uint64_t ticks = (uint64_t(utc.dwHighDateTime) << 32) | utc.dwLowDateTime;
            const auto middle = before.QuadPart + (after.QuadPart - before.QuadPart) / 2;
            const auto age = (middle - info.LastPresentTime.QuadPart) * (1000000.0 / hz.QuadPart);
            const auto unix_us = static_cast<int64_t>((ticks - 116444736000000000ULL) / 10) - static_cast<int64_t>(age);
            std::printf("{\"stage\":\"P_composed\",\"frame\":%d,\"first_present_known\":%s,\"qpc\":%lld,\"qpc_hz\":%lld,"
                        "\"utc_us\":%lld,\"clock_sample_us\":%.3f,\"accumulated\":%u,\"refresh_num\":%u,\"refresh_den\":%u}\n",
                        id, previous >= 0 && info.AccumulatedFrames == 1 ? "true" : "false",
                        info.LastPresentTime.QuadPart, hz.QuadPart, static_cast<long long>(unix_us),
                        (after.QuadPart - before.QuadPart) * (1000000.0 / hz.QuadPart), info.AccumulatedFrames,
                        output_desc.ModeDesc.RefreshRate.Numerator, output_desc.ModeDesc.RefreshRate.Denominator);
            ++samples;
        }
        previous = id;
    }
    return samples >= 2 ? 0 : 1;
}

int main(int argc, char** argv) {
    try {
        if (argc == 2 && std::string(argv[1]) == "--self-test") return self_test();
        if (argc != 6) { std::fputs("visible_frame X Y WIDTH HEIGHT SECONDS\n", stderr); return 2; }
        int x = std::stoi(argv[1]), y = std::stoi(argv[2]), w = std::stoi(argv[3]);
        int h = std::stoi(argv[4]), seconds = std::stoi(argv[5]);
        if (w < 24 || h < 12 || w > 8192 || h > 8192 || seconds < 1 || seconds > 86400)
            throw std::runtime_error("invalid marker bounds or duration");
        ComPtr<IDXGIFactory1> factory;
        check(CreateDXGIFactory1(IID_PPV_ARGS(&factory)), "DXGI factory");
        for (UINT i = 0; ; ++i) {
            ComPtr<IDXGIAdapter1> adapter;
            HRESULT hr = factory->EnumAdapters1(i, &adapter);
            if (hr == DXGI_ERROR_NOT_FOUND) break;
            check(hr, "adapter");
            for (UINT j = 0; ; ++j) {
                ComPtr<IDXGIOutput> output;
                hr = adapter->EnumOutputs(j, &output);
                if (hr == DXGI_ERROR_NOT_FOUND) break;
                check(hr, "output");
                DXGI_OUTPUT_DESC desc{};
                check(output->GetDesc(&desc), "output bounds");
                const RECT& r = desc.DesktopCoordinates;
                if (desc.AttachedToDesktop && x >= r.left && y >= r.top &&
                    int64_t(x) + w <= r.right && int64_t(y) + h <= r.bottom)
                    return observe(adapter.Get(), output.Get(), x-r.left, y-r.top, w, h, seconds);
            }
        }
        throw std::runtime_error("marker must be entirely on one attached display");
    } catch (const std::exception& e) { std::fprintf(stderr, "%s\n", e.what()); return 2; }
}
