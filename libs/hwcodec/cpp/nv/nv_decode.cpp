#define FFNV_LOG_FUNC
#define FFNV_DEBUG_LOG_FUNC

#include <DirectXMath.h>
#include <Samples/NvCodec/NvDecoder/NvDecoder.h>
#include <Samples/Utils/NvCodecUtils.h>
#include <algorithm>
#include <array>
#include <d3dcompiler.h>
#include <directxcolors.h>
#include <iostream>
#include <libavutil/pixfmt.h>
#include <thread>
#include <vector>

#include "callback.h"
#include "common.h"
#include "system.h"
#include "util.h"

#define LOG_MODULE "CUVID"
#include "log.h"

#define NUMVERTICES 6

using namespace DirectX;

namespace {

#define succ(call) ((call) == 0)

class CUVIDAutoUnmapper {
  CudaFunctions *cudl_ = NULL;
  CUgraphicsResource *resources_;
  unsigned count_;
  CUstream stream_;

public:
  CUVIDAutoUnmapper(CudaFunctions *cudl, CUgraphicsResource *resources, unsigned count, CUstream stream)
      : cudl_(cudl), resources_(resources), count_(count), stream_(stream) {
    if (!succ(cudl->cuGraphicsMapResources(count_, resources_, stream_))) {
      LOG_TRACE(std::string("cuGraphicsMapResources failed"));
      NVDEC_THROW_ERROR("cuGraphicsMapResources failed", CUDA_ERROR_UNKNOWN);
    }
  }
  bool unmap() {
    const unsigned count = count_;
    count_ = 0;
    return succ(cudl_->cuGraphicsUnmapResources(count, resources_, stream_));
  }
  ~CUVIDAutoUnmapper() { if (count_) unmap(); }
};

class CUVIDAutoCtxPopper {
  CudaFunctions *cudl_ = NULL;

public:
  CUVIDAutoCtxPopper(CudaFunctions *cudl, CUcontext cuContext) : cudl_(cudl) {
    if (!succ(cudl->cuCtxPushCurrent(cuContext))) {
      LOG_TRACE(std::string("cuCtxPushCurrent failed"));
      NVDEC_THROW_ERROR("cuCtxPopCurrent failed", CUDA_ERROR_UNKNOWN);
    }
  }
  ~CUVIDAutoCtxPopper() {
    if (!succ(cudl_->cuCtxPopCurrent(NULL))) {
      LOG_TRACE(std::string("cuCtxPopCurrent failed"));
      // NVDEC_THROW_ERROR("cuCtxPopCurrent failed", CUDA_ERROR_UNKNOWN);
    }
  }
};

void load_driver(CudaFunctions **pp_cudl, CuvidFunctions **pp_cvdl) {
  if (cuda_load_functions(pp_cudl, NULL) < 0) {
    LOG_TRACE(std::string("cuda_load_functions failed"));
    NVDEC_THROW_ERROR("cuda_load_functions failed", CUDA_ERROR_UNKNOWN);
  }
  if (cuvid_load_functions(pp_cvdl, NULL) < 0) {
    cuda_free_functions(pp_cudl);
    LOG_TRACE(std::string("cuvid_load_functions failed"));
    NVDEC_THROW_ERROR("cuvid_load_functions failed", CUDA_ERROR_UNKNOWN);
  }
}

void free_driver(CudaFunctions **pp_cudl, CuvidFunctions **pp_cvdl) {
  if (*pp_cvdl) {
    cuvid_free_functions(pp_cvdl);
    *pp_cvdl = NULL;
  }
  if (*pp_cudl) {
    cuda_free_functions(pp_cudl);
    *pp_cudl = NULL;
  }
}

typedef struct _VERTEX {
  DirectX::XMFLOAT3 Pos;
  DirectX::XMFLOAT2 TexCoord;
} VERTEX;

class CuvidDecoder {
public:
  CudaFunctions *cudl_ = NULL;
  CuvidFunctions *cvdl_ = NULL;
  NvDecoder *dec_ = NULL;
  CUcontext cuContext_ = NULL;
  CUgraphicsResource cuResource_[3] = {};
  ComPtr<ID3D11Texture2D> textures_[3];
  std::array<ComPtr<ID3D11RenderTargetView>, 4> render_targets_;
  std::vector<ComPtr<ID3D11Texture2D>> ready_textures_;
  ComPtr<ID3D11ShaderResourceView> SRV_[3];
  ComPtr<ID3D11VertexShader> vertexShader_ = NULL;
  ComPtr<ID3D11PixelShader> pixelShader_ = NULL;
  ComPtr<ID3D11SamplerState> samplerLinear_ = NULL;
  std::unique_ptr<NativeDevice> native_ = nullptr;

  void *device_;
  int64_t luid_;
  DataFormat dataFormat_;

  bool prepare_tried_ = false;
  bool prepare_ok_ = false;

  bool planar_ = false;
  int width_ = 0;
  int height_ = 0;
  CUVIDEOFORMAT last_video_format_ = {};

public:
  CuvidDecoder(void *device, int64_t luid, DataFormat dataFormat) {
    device_ = device;
    luid_ = luid;
    dataFormat_ = dataFormat;
    ZeroMemory(&last_video_format_, sizeof(last_video_format_));
    load_driver(&cudl_, &cvdl_);
  }

  bool init() {
    if (!cvdl_->cuvidGetDecoderCaps)
      return false;
    if (!succ(cudl_->cuInit(0))) {
      LOG_ERROR(std::string("cuInit failed"));
      return false;
    }
    CUdevice cuDevice = 0;
    native_ = std::make_unique<NativeDevice>();
    if (!native_->Init(luid_, (ID3D11Device *)device_, static_cast<int>(render_targets_.size()))) {
      LOG_ERROR(std::string("Failed to init native device"));
      return false;
    }
    native_->InitTextureWait();
    if (!succ(cudl_->cuD3D11GetDevice(&cuDevice, native_->adapter_.Get()))) {
      LOG_ERROR(std::string("Failed to get cuDevice"));
      return false;
    }

    if (!succ(cudl_->cuCtxCreate(&cuContext_, 0, cuDevice))) {
      LOG_ERROR(std::string("Failed to create cuContext"));
      return false;
    }
    // Restore the caller's current context. A multi-display viewer can create
    // and use several independent decoders on the same thread.
    if (!succ(cudl_->cuCtxPopCurrent(nullptr)))
      return false;
    if (!create_nvdecoder()) {
      LOG_ERROR(std::string("Failed to create nvdecoder"));
      return false;
    }
    return true;
  }

  int decode(uint8_t *data, int len, DecodeCallback callback, void *obj, bool output) {
    if (!data || len <= 0)
      return -1;
    CUVIDAutoCtxPopper current(cudl_, cuContext_);
    ready_textures_.clear();
    int result = decode_and_recreate(data, len, output);
    if (result == -2) {
      // The old parser may have emitted pictures before the sequence changed.
      ready_textures_.clear();
      result = dec_->Decode(data, len, CUVID_PKT_ENDOFPICTURE, 0, output);
    }
    if (result < 0 || (output && ready_textures_.empty()))
      return -1;
    if (callback) {
      for (const auto &texture : ready_textures_)
        callback(texture.Get(), obj);
    }
    return 0;
  }

  bool render_mapped_frame(CUdeviceptr source, unsigned pitch, unsigned plane_rows, CUstream stream) {
    const auto video = dec_->GetLatestVideoFormat();
    const auto format = dec_->GetOutputFormat();
    const bool planar = format == cudaVideoSurfaceFormat_YUV444;
    if (video.bit_depth_luma_minus8 != 0 ||
        (planar ? video.chroma_format != cudaVideoChromaFormat_444
                : (format != cudaVideoSurfaceFormat_NV12 ||
                   video.chroma_format != cudaVideoChromaFormat_420)))
      return false;
    int width = dec_->GetWidth();
    int height = dec_->GetHeight();
    const auto &old = last_video_format_.video_signal_description;
    const auto &signal = video.video_signal_description;
    if (prepare_tried_ && (width != width_ || height != height_ || planar != planar_ ||
        old.matrix_coefficients != signal.matrix_coefficients ||
        old.video_full_range_flag != signal.video_full_range_flag))
      reset_prepare();
    width_ = width;
    height_ = height;
    planar_ = planar;
    last_video_format_ = video;
    if (!prepare()) {
      LOG_ERROR(std::string("prepare failed"));
      return false;
    }
    if (!copy_cuda_frame(source, pitch, plane_rows, stream)) {
      LOG_ERROR(std::string("copy_cuda_frame failed"));
      return false;
    }
    if (!native_->EnsureTexture(width, height) || !set_rtv(native_->next()))
      return false;
    native_->context_->Draw(NUMVERTICES, 0);
    // CUDA unmap orders the plane copies before this draw. Wait before exposing
    // the shared texture to the UI and returning the borrowed surface to NVDEC.
    if (!native_->WaitForTexture()) {
      LOG_ERROR(std::string("D3D texture completion failed"));
      return false;
    }
    ready_textures_.emplace_back(native_->GetCurrentTexture());
    return true;
  }

  void destroy() {
    if (dec_) {
      delete dec_;
      dec_ = nullptr;
    }
    if (cudl_ && cuContext_) {
      cudl_->cuCtxPushCurrent(cuContext_);
      for (int i = 0; i < 3; i++) {
        if (cuResource_[i]) {
          cudl_->cuGraphicsUnregisterResource(cuResource_[i]);
          cuResource_[i] = NULL;
        }
      }
      cudl_->cuCtxPopCurrent(NULL);
      cudl_->cuCtxDestroy(cuContext_);
      cuContext_ = NULL;
    }
    free_driver(&cudl_, &cvdl_);
  }

private:
  void reset_prepare() {
    prepare_tried_ = false;
    prepare_ok_ = false;
    if (cudl_ && cuContext_) {
      cudl_->cuCtxPushCurrent(cuContext_);
      for (int i = 0; i < 3; i++) {
        if (cuResource_[i]) {
          cudl_->cuGraphicsUnregisterResource(cuResource_[i]);
          cuResource_[i] = nullptr;
        }
      }
      cudl_->cuCtxPopCurrent(NULL);
    }
    for (int i = 0; i < 3; i++) {
      textures_[i].Reset();
      SRV_[i].Reset();
    }
    for (auto &target : render_targets_)
      target.Reset();
    vertexShader_.Reset();
    pixelShader_.Reset();
    samplerLinear_.Reset();
  }

  bool prepare() {
    if (prepare_tried_) {
      return prepare_ok_;
    }
    prepare_tried_ = true;

    if (!set_srv())
      return false;
    if (!set_view_port())
      return false;
    if (!set_sample())
      return false;
    if (!set_shader())
      return false;
    if (!set_vertex_buffer())
      return false;
    if (!register_texture())
      return false;

    prepare_ok_ = true;
    return true;
  }

  int plane_count() const { return planar_ ? 3 : 2; }

  bool copy_cuda_frame(CUdeviceptr source, unsigned pitch, unsigned plane_rows, CUstream stream) {
    int width = dec_->GetWidth();
    int height = dec_->GetHeight();
    int chromaHeight = dec_->GetChromaHeight();

    // NVDEC spaces planes by the coded surface height, even when the visible
    // rectangle is shorter. Copy only visible pixels into the D3D textures.
    const size_t plane_stride = size_t(pitch) * plane_rows;
    CUVIDAutoUnmapper mapped(cudl_, cuResource_, plane_count(), stream);
    for (int i = 0; i < plane_count(); i++) {
      CUarray dstArray;
      if (!succ(cudl_->cuGraphicsSubResourceGetMappedArray(
              &dstArray, cuResource_[i], 0, 0)))
        return false;
      CUDA_MEMCPY2D m = {0};
      m.srcMemoryType = CU_MEMORYTYPE_DEVICE;
      m.srcDevice = source + plane_stride * i;
      m.srcPitch = pitch;
      m.dstMemoryType = CU_MEMORYTYPE_ARRAY;
      m.dstArray = dstArray;
      m.WidthInBytes = width;
      m.Height = i == 0 ? height : chromaHeight;
      if (!succ(cudl_->cuMemcpy2DAsync(&m, stream)))
        return false;
    }
    return mapped.unmap();
  }

  // return:
  // >=0: accepted, with displayable textures in ready_textures_
  // -1: failed
  // -2: recreated, please decode again
  int decode_and_recreate(uint8_t *data, int len, bool output) {
    int count = -1;
    // The most recently parsed sequence may belong to an undisplayed reference.
    const auto old = dec_->GetLatestVideoFormat();
    try {
      count = dec_->Decode(data, len, CUVID_PKT_ENDOFPICTURE, 0, output);
    } catch (const std::exception &e) {
      LOG_TRACE(std::string("decode: ") + e.what());
    }
    const auto next = dec_->GetLatestVideoFormat();
    const auto &a = old.display_area;
    const auto &b = next.display_area;
    // CUVID cannot reconfigure chroma or bit depth on an existing decoder.
    // Retry the sequence boundary once, including when parsing emitted no frame.
    if ((old.coded_width && next.coded_width &&
         (old.chroma_format != next.chroma_format ||
          old.bit_depth_luma_minus8 != next.bit_depth_luma_minus8 ||
          a.left != b.left || a.right != b.right || a.top != b.top || a.bottom != b.bottom)) ||
        (dec_->GetMaxWidth() && (next.coded_width > dec_->GetMaxWidth() ||
                                next.coded_height > dec_->GetMaxHeight())))
      return create_nvdecoder() ? -2 : -1;
    return count;
  }

  bool set_srv() {
    int width = dec_->GetWidth();
    int height = dec_->GetHeight();
    int chromaHeight = dec_->GetChromaHeight();
    LOG_TRACE(std::string("width:") + std::to_string(width) +
              ", height:" + std::to_string(height) +
              ", chromaHeight:" + std::to_string(chromaHeight));

    D3D11_TEXTURE2D_DESC desc;
    ZeroMemory(&desc, sizeof(desc));
    desc.Width = width;
    desc.Height = height;
    desc.MipLevels = 1;
    desc.ArraySize = 1;
    desc.Format = DXGI_FORMAT_R8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.SampleDesc.Quality = 0;
    desc.MiscFlags = 0;
    desc.Usage = D3D11_USAGE_DEFAULT;
    desc.BindFlags = D3D11_BIND_SHADER_RESOURCE;
    desc.CPUAccessFlags = 0;
    ID3D11ShaderResourceView *views[3] = {};
    for (int i = 0; i < plane_count(); ++i) {
      if (i == 1 && !planar_) {
        desc.Format = DXGI_FORMAT_R8G8_UNORM;
        desc.Width = width / 2;
        desc.Height = chromaHeight;
      }
      HRB(native_->device_->CreateTexture2D(&desc, nullptr, textures_[i].ReleaseAndGetAddressOf()));
      HRB(native_->device_->CreateShaderResourceView(textures_[i].Get(), nullptr,
                                                     SRV_[i].ReleaseAndGetAddressOf()));
      views[i] = SRV_[i].Get();
    }
    native_->context_->PSSetShaderResources(0, 3, views);
    return true;
  }

  bool set_rtv(int index) {
    auto &target = render_targets_[index];
    if (!target) {
      HRB(native_->device_->CreateRenderTargetView(native_->GetCurrentTexture(), nullptr,
                                                    target.GetAddressOf()));
    }
    // The shader writes every pixel of this output texture.
    native_->context_->OMSetRenderTargets(1, target.GetAddressOf(), nullptr);
    return true;
  }

  bool set_view_port() {
    int width = dec_->GetWidth();
    int height = dec_->GetHeight();

    D3D11_VIEWPORT vp;
    vp.Width = (FLOAT)(width);
    vp.Height = (FLOAT)(height);
    vp.MinDepth = 0.0f;
    vp.MaxDepth = 1.0f;
    vp.TopLeftX = 0;
    vp.TopLeftY = 0;
    native_->context_->RSSetViewports(1, &vp);

    return true;
  }

  bool set_sample() {
    D3D11_SAMPLER_DESC sampleDesc = CD3D11_SAMPLER_DESC(CD3D11_DEFAULT());
    HRB(native_->device_->CreateSamplerState(
        &sampleDesc, samplerLinear_.ReleaseAndGetAddressOf()));
    native_->context_->PSSetSamplers(0, 1, samplerLinear_.GetAddressOf());
    return true;
  }

  bool set_shader() {
#include "nv_yuv_ps.h"
#include "vertex_shader.h"
    HRB(native_->device_->CreateVertexShader(
        g_VS, sizeof(g_VS), nullptr, vertexShader_.ReleaseAndGetAddressOf()));
    HRB(native_->device_->CreatePixelShader(nv_yuv_ps, sizeof(nv_yuv_ps), nullptr,
                                            pixelShader_.ReleaseAndGetAddressOf()));
    const auto &signal = last_video_format_.video_signal_description;
    const bool full = signal.video_full_range_flag != 0;
    // H.273 matrix coefficients: BT.709, BT.2020 non-constant, or BT.601.
    const float kr = signal.matrix_coefficients == 1 ? 0.2126f :
                     signal.matrix_coefficients == 9 ? 0.2627f : 0.299f;
    const float kb = signal.matrix_coefficients == 1 ? 0.0722f :
                     signal.matrix_coefficients == 9 ? 0.0593f : 0.114f;
    const float kg = 1.0f - kr - kb;
    const float conversion[] = {
        full ? 0.f : 16.f / 255.f, full ? 1.f : 255.f / 219.f,
        full ? 1.f : 255.f / 224.f, planar_ ? 1.f : 0.f,
        2.f * (1.f - kr), -2.f * kb * (1.f - kb) / kg,
        -2.f * kr * (1.f - kr) / kg, 2.f * (1.f - kb)};
    D3D11_BUFFER_DESC desc = {};
    desc.ByteWidth = sizeof(conversion);
    desc.Usage = D3D11_USAGE_IMMUTABLE;
    desc.BindFlags = D3D11_BIND_CONSTANT_BUFFER;
    D3D11_SUBRESOURCE_DATA data = {};
    data.pSysMem = conversion;
    ComPtr<ID3D11Buffer> constants;
    HRB(native_->device_->CreateBuffer(&desc, &data, constants.GetAddressOf()));
    native_->context_->PSSetConstantBuffers(0, 1, constants.GetAddressOf());

    // set InputLayout
    constexpr std::array<D3D11_INPUT_ELEMENT_DESC, 2> Layout = {{
        {"POSITION", 0, DXGI_FORMAT_R32G32B32_FLOAT, 0, 0,
         D3D11_INPUT_PER_VERTEX_DATA, 0},
        {"TEXCOORD", 0, DXGI_FORMAT_R32G32_FLOAT, 0, 12,
         D3D11_INPUT_PER_VERTEX_DATA, 0},
    }};
    ComPtr<ID3D11InputLayout> inputLayout = NULL;
    HRB(native_->device_->CreateInputLayout(Layout.data(), Layout.size(), g_VS,
                                            ARRAYSIZE(g_VS),
                                            inputLayout.GetAddressOf()));
    native_->context_->IASetInputLayout(inputLayout.Get());

    native_->context_->VSSetShader(vertexShader_.Get(), NULL, 0);
    native_->context_->PSSetShader(pixelShader_.Get(), NULL, 0);

    return true;
  }

  bool set_vertex_buffer() {
    UINT Stride = sizeof(VERTEX);
    UINT Offset = 0;
    FLOAT blendFactor[4] = {0.f, 0.f, 0.f, 0.f};
    native_->context_->OMSetBlendState(nullptr, blendFactor, 0xffffffff);

    native_->context_->IASetPrimitiveTopology(
        D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);

    // set VertexBuffers
    VERTEX Vertices[NUMVERTICES] = {
        {XMFLOAT3(-1.0f, -1.0f, 0), XMFLOAT2(0.0f, 1.0f)},
        {XMFLOAT3(-1.0f, 1.0f, 0), XMFLOAT2(0.0f, 0.0f)},
        {XMFLOAT3(1.0f, -1.0f, 0), XMFLOAT2(1.0f, 1.0f)},
        {XMFLOAT3(1.0f, -1.0f, 0), XMFLOAT2(1.0f, 1.0f)},
        {XMFLOAT3(-1.0f, 1.0f, 0), XMFLOAT2(0.0f, 0.0f)},
        {XMFLOAT3(1.0f, 1.0f, 0), XMFLOAT2(1.0f, 0.0f)},
    };
    D3D11_BUFFER_DESC BufferDesc;
    RtlZeroMemory(&BufferDesc, sizeof(BufferDesc));
    BufferDesc.Usage = D3D11_USAGE_DEFAULT;
    BufferDesc.ByteWidth = sizeof(VERTEX) * NUMVERTICES;
    BufferDesc.BindFlags = D3D11_BIND_VERTEX_BUFFER;
    BufferDesc.CPUAccessFlags = 0;
    D3D11_SUBRESOURCE_DATA InitData;
    RtlZeroMemory(&InitData, sizeof(InitData));
    InitData.pSysMem = Vertices;
    ComPtr<ID3D11Buffer> VertexBuffer = nullptr;
    // Create vertex buffer
    HRB(native_->device_->CreateBuffer(&BufferDesc, &InitData, &VertexBuffer));
    native_->context_->IASetVertexBuffers(0, 1, VertexBuffer.GetAddressOf(),
                                          &Stride, &Offset);

    return true;
  }

  bool register_texture() {
    bool ret = true;
    for (int i = 0; i < plane_count(); i++) {
      if (!succ(cudl_->cuGraphicsD3D11RegisterResource(
              &cuResource_[i], textures_[i].Get(),
              CU_GRAPHICS_REGISTER_FLAGS_NONE))) {
        ret = false;
        break;
      }
      if (!succ(cudl_->cuGraphicsResourceSetMapFlags(
              cuResource_[i], CU_GRAPHICS_REGISTER_FLAGS_WRITE_DISCARD))) {
        ret = false;
        break;
      }
    }

    return ret;
  }

  bool dataFormat_to_cuCodecID(DataFormat dataFormat, cudaVideoCodec &cuda) {
    switch (dataFormat) {
    case H264:
      cuda = cudaVideoCodec_H264;
      break;
    case H265:
      cuda = cudaVideoCodec_HEVC;
      break;
    default:
      return false;
    }
    return true;
  }

  bool create_nvdecoder() {
    LOG_TRACE(std::string("create nvdecoder"));
    bool bUseDeviceFrame = true;
    bool bLowLatency = true;
    bool bDeviceFramePitched = false; // applies only to SDK-owned buffers
    cudaVideoCodec cudaCodecID;
    if (!dataFormat_to_cuCodecID(dataFormat_, cudaCodecID)) {
      return false;
    }
    CUVIDAutoCtxPopper current(cudl_, cuContext_);
    auto next = std::make_unique<NvDecoder>(cudl_, cvdl_, cuContext_, bUseDeviceFrame,
                                            cudaCodecID, bLowLatency, bDeviceFramePitched);
    next->SetMappedFrameConsumer([](void *user, CUdeviceptr source, unsigned pitch,
                                    unsigned plane_rows, CUstream stream) {
      return static_cast<CuvidDecoder *>(user)->render_mapped_frame(source, pitch, plane_rows, stream);
    }, this);
    delete dec_;
    dec_ = next.release();
    return true;
  }
};

} // namespace

extern "C" {

int nv_decode_driver_support() {
  try {
    CudaFunctions *cudl = NULL;
    CuvidFunctions *cvdl = NULL;
    load_driver(&cudl, &cvdl);
    free_driver(&cudl, &cvdl);
    return 0;
  } catch (const std::exception &e) {
  }
  return -1;
}

bool nv_decoder_output_i444(void *decoder) {
  return static_cast<CuvidDecoder *>(decoder)->planar_;
}

int nv_destroy_decoder(void *decoder) {
  try {
    CuvidDecoder *p = (CuvidDecoder *)decoder;
    if (p) {
      p->destroy();
      delete p;
      p = NULL;
    }
    return 0;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("destroy failed: ") + e.what());
  }
  return -1;
}

void *nv_new_decoder(void *device, int64_t luid,
                     DataFormat dataFormat) {
  CuvidDecoder *p = NULL;
  try {
    p = new CuvidDecoder(device, luid, dataFormat);
    if (!p) {
      goto _exit;
    }
    if (p->init())
      return p;
  } catch (const std::exception &ex) {
    LOG_ERROR(std::string("destroy failed: ") + ex.what());
    goto _exit;
  }

_exit:
  if (p) {
    p->destroy();
    delete p;
    p = NULL;
  }
  return NULL;
}

static int decode_picture(void *decoder, uint8_t *data, int len, DecodeCallback callback,
                          void *obj, bool output) {
  try {
    CuvidDecoder *p = (CuvidDecoder *)decoder;
    if (p->decode(data, len, callback, obj, output) == 0) {
      return HWCODEC_SUCCESS;
    }
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("decode failed: ") + e.what());
  }
  return HWCODEC_ERR_COMMON;
}

int nv_decode(void *decoder, uint8_t *data, int len, DecodeCallback callback, void *obj) {
  return decode_picture(decoder, data, len, callback, obj, true);
}

int nv_decode_no_output(void *decoder, uint8_t *data, int len) {
  return decode_picture(decoder, data, len, nullptr, nullptr, false);
}

int nv_test_decode(int64_t *outLuids, int32_t *outVendors, int32_t maxDescNum,
                   int32_t *outDescNum, DataFormat dataFormat,
                   uint8_t *data, int32_t length, const int64_t *excludedLuids, const int32_t *excludeFormats, int32_t excludeCount) {
  try {
    Adapters adapters;
    if (!adapters.Init(ADAPTER_VENDOR_NVIDIA))
      return -1;
    int count = 0;
    for (auto &adapter : adapters.adapters_) {
      int64_t currentLuid = LUID(adapter.get()->desc1_);
      if (util::skip_test(excludedLuids, excludeFormats, excludeCount, currentLuid, dataFormat)) {
        continue;
      }
      
      CuvidDecoder *p = (CuvidDecoder *)nv_new_decoder(
          nullptr, currentLuid, dataFormat);
      if (!p)
        continue;
      auto start = util::now();
      bool succ = nv_decode(p, data, length, nullptr, nullptr) == 0;
      int64_t elapsed = util::elapsed_ms(start);
      if (succ && elapsed < TEST_TIMEOUT_MS) {
        outLuids[count] = currentLuid;
        outVendors[count] = VENDOR_NV;
        count += 1;
      }
      p->destroy();
      delete p;
      p = nullptr;
      if (count >= maxDescNum)
        break;
    }
    *outDescNum = count;
    return 0;
  } catch (const std::exception &e) {
    LOG_ERROR(std::string("test failed: ") + e.what());
  }
  return -1;
}
} // extern "C"
