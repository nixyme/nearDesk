#define NOMINMAX
#include <windows.h>
#include <d3d11.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
#include <chrono>
#include <cstdio>
#include <vector>
#include <algorithm>
using Microsoft::WRL::ComPtr;
using Clock=std::chrono::steady_clock;
static double us(Clock::time_point a,Clock::time_point b){return std::chrono::duration<double,std::micro>(b-a).count();}
static void check(HRESULT hr){if(FAILED(hr)){printf("{\"error_hresult\":\"%08lx\"}\n",hr);exit(1);}}
static void stats(const char* name,std::vector<double> v){std::sort(v.begin(),v.end());printf("\"%s\":[%.3f,%.3f,%.3f]",name,v.empty()?0:v[v.size()/2],v.empty()?0:v[std::min(v.size()-1,size_t(v.size()*.95))],v.empty()?0:v.back());}
int main(int argc,char** argv){
 int hold_ms=argc>1?atoi(argv[1]):0;
 ComPtr<IDXGIFactory1> factory;check(CreateDXGIFactory1(IID_PPV_ARGS(&factory)));
 ComPtr<IDXGIAdapter1> adapter;ComPtr<IDXGIOutput> output;
 for(UINT ai=0;factory->EnumAdapters1(ai,&adapter)!=DXGI_ERROR_NOT_FOUND;++ai){
  for(UINT oi=0;adapter->EnumOutputs(oi,&output)!=DXGI_ERROR_NOT_FOUND;++oi){DXGI_OUTPUT_DESC d;check(output->GetDesc(&d));if(d.AttachedToDesktop&&d.DesktopCoordinates.left==0&&d.DesktopCoordinates.top==0)goto found;output.Reset();}
  adapter.Reset();
 }
 return 2;
 found:
 ComPtr<ID3D11Device> device;ComPtr<ID3D11DeviceContext> ctx;
 check(D3D11CreateDevice(adapter.Get(),D3D_DRIVER_TYPE_UNKNOWN,nullptr,0,nullptr,0,D3D11_SDK_VERSION,&device,nullptr,&ctx));
 ComPtr<IDXGIOutput1> out1;check(output.As(&out1));
 for(int mode=0;mode<3;++mode){
  ComPtr<IDXGIOutputDuplication> dup;check(out1->DuplicateOutput(device.Get(),&dup));
  ComPtr<ID3D11Texture2D> staging;
  std::vector<double> acquire,readback,arrival;unsigned idle=0,no_present=0; auto start=Clock::now();
  while(us(start,Clock::now())<12000000){
   auto before=Clock::now();DXGI_OUTDUPL_FRAME_INFO info={};ComPtr<IDXGIResource> resource;
   HRESULT hr=dup->AcquireNextFrame(50,&info,&resource);auto got=Clock::now();
   if(hr==DXGI_ERROR_WAIT_TIMEOUT){++idle;continue;}check(hr);
   if(!info.LastPresentTime.QuadPart){++no_present;check(dup->ReleaseFrame());continue;}
   if(mode){
    ComPtr<ID3D11Texture2D> src;check(resource.As(&src));
    if(!staging||mode==1){staging.Reset();D3D11_TEXTURE2D_DESC d;src->GetDesc(&d);d.Usage=D3D11_USAGE_STAGING;d.BindFlags=0;d.CPUAccessFlags=D3D11_CPU_ACCESS_READ;d.MiscFlags=0;check(device->CreateTexture2D(&d,nullptr,&staging));}
    ctx->CopyResource(staging.Get(),src.Get());D3D11_MAPPED_SUBRESOURCE mapped;check(ctx->Map(staging.Get(),0,D3D11_MAP_READ,0,&mapped));ctx->Unmap(staging.Get(),0);
   }
   auto ready=Clock::now();acquire.push_back(us(before,got));readback.push_back(us(got,ready));arrival.push_back(us(start,ready));
   if(hold_ms)Sleep(hold_ms);
   check(dup->ReleaseFrame());
  }
  double duration=us(start,Clock::now());std::vector<double> gaps;for(size_t i=1;i<arrival.size();++i)gaps.push_back(arrival[i]-arrival[i-1]);
  printf("{\"mode\":%d,\"hold_ms\":%d,\"frames\":%zu,\"duration_ms\":%.3f,\"fps\":%.3f,\"idle\":%u,\"no_present\":%u,",mode,hold_ms,arrival.size(),duration/1000,arrival.size()*1000000/duration,idle,no_present);
  stats("acquire_us",acquire);printf(",");stats("readback_us",readback);printf(",");stats("gap_us",gaps);printf("}\n");fflush(stdout);
 }
}
