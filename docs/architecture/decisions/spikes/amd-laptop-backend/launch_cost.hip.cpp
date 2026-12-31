// SPDX-License-Identifier: Apache-2.0
// Build: hipcc -O2 --offload-arch=gfx1030 -x hip launch_cost.hip.cpp -o launch_cost
// Cost of ordered launches: plain, and recorded once in a hipGraph and replayed.
#include <hip/hip_runtime.h>
#include <chrono>
#include <cstdio>
#include <vector>
#include <algorithm>
#define CK(x) do{hipError_t e=(x);if(e!=hipSuccess){printf("%s: %s\n",#x,hipGetErrorString(e));exit(1);}}while(0)
__global__ void empty(unsigned*p,int n){}
__global__ void step(unsigned*p,int n){ // each launch depends on the one before
  unsigned i=blockIdx.x*blockDim.x+threadIdx.x; unsigned v=p[i]; for(int k=0;k<n;k++) v=v*1664525u+1013904223u; p[i]=v+1; }
static double now(){return std::chrono::duration<double,std::micro>(std::chrono::steady_clock::now().time_since_epoch()).count();}
template<class F> static void run(const char*name,F k,unsigned*p,int blocks,int work,int N,int G){
  size_t words=blocks*256; std::vector<unsigned> a(words),b(words); std::vector<double> enq,tot,gr,rt,upd;
  for(int r=0;r<9;r++){
    CK(hipMemset(p,0,words*4)); CK(hipDeviceSynchronize());
    double t=now(); for(int i=0;i<N;i++) k<<<blocks,256>>>(p,work); double e=now(); CK(hipDeviceSynchronize()); double f=now();
    enq.push_back((e-t)/N); tot.push_back((f-t)/N);
    t=now(); for(int i=0;i<200;i++){k<<<blocks,256>>>(p,work);CK(hipDeviceSynchronize());} rt.push_back((now()-t)/200);
  }
  CK(hipMemset(p,0,words*4)); for(int i=0;i<N;i++) k<<<blocks,256>>>(p,work); CK(hipMemcpy(a.data(),p,words*4,hipMemcpyDeviceToHost));
  hipGraph_t g; CK(hipGraphCreate(&g,0)); std::vector<hipGraphNode_t> nodes(G); void*args[]={&p,&work}; hipKernelNodeParams kp={};
  kp.func=(void*)k; kp.gridDim=dim3(blocks); kp.blockDim=dim3(256); kp.kernelParams=args; double t=now();
  for(int i=0;i<G;i++) CK(hipGraphAddKernelNode(&nodes[i],g,i?&nodes[i-1]:nullptr,i?1:0,&kp));
  hipGraphExec_t x; CK(hipGraphInstantiate(&x,g,nullptr,nullptr,0)); double build=(now()-t)/G;
  CK(hipGraphLaunch(x,0)); CK(hipDeviceSynchronize());
  for(int r=0;r<9;r++){ CK(hipMemset(p,0,words*4)); CK(hipDeviceSynchronize()); t=now(); for(int i=0;i<N/G;i++) CK(hipGraphLaunch(x,0)); CK(hipDeviceSynchronize()); gr.push_back((now()-t)/N);
    t=now(); for(int i=0;i<G;i++) CK(hipGraphExecKernelNodeSetParams(x,nodes[i],&kp)); upd.push_back((now()-t)/G);}
  CK(hipMemset(p,0,words*4)); for(int i=0;i<N/G;i++) CK(hipGraphLaunch(x,0)); CK(hipMemcpy(b.data(),p,words*4,hipMemcpyDeviceToHost));
  auto med=[](std::vector<double>v){std::sort(v.begin(),v.end());return v[v.size()/2];};
  printf("%-6s blocks %3d work %5d | enqueue %6.2f  queued total %7.2f  with wait %7.2f | graph %7.2f  build %6.2f  update %5.2f  us per launch | %s\n",name,blocks,work,med(enq),med(tot),med(rt),med(gr),build,med(upd),a==b?"same result":"DIFFERENT");
  CK(hipGraphExecDestroy(x)); CK(hipGraphDestroy(g)); }
int main(){ hipDeviceProp_t d; CK(hipGetDeviceProperties(&d,0)); printf("%s, %s, %d CUs\n",d.name,d.gcnArchName,d.multiProcessorCount);
  unsigned*p; CK(hipMalloc(&p,64*256*4)); empty<<<1,256>>>(p,0); CK(hipDeviceSynchronize());
  run("empty",empty,p,1,0,4096,512); run("empty",empty,p,8,0,4096,512);
  for(int w:{0,200,2000}) run("step",step,p,1,w,2048,512);
  run("step",step,p,8,200,2048,512); }
