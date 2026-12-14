/* Checks patches/ps2/0013 (pcsx2/HostFloatRounding.h): the EFU's host-float instructions computed the way
 * the wasm build computes them, in nearest arithmetic with software rounding, against the same expressions
 * run by this Mac's FPU with FPCR set to the VU's register (round toward zero, flush to zero).
 * Apple silicon only; after scripts/build-core.sh ps2 web has filled .cache/ps2:
 *
 *   clang -O2 -ffp-contract=off -I.cache/ps2 tools/host-float-rounding.c -o /tmp/hfr && /tmp/hfr 2000000 20
 *
 * Every instruction must report 0 mismatches. NEAR=1 compares nearest hardware instead: it must not
 * (the check that the FPCR write reached the arithmetic). */
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <stdbool.h>
/* The header's own include of FPControl.h is skipped: this guard and enum stand in for it. */
#define PCSX2_FPCONTROL_H
#define PCSX2_INLINE inline __attribute__((always_inline))
enum FPRoundMode { FPROUND_NEAREST, FPROUND_NEGATIVE_INFINITY, FPROUND_POSITIVE_INFINITY, FPROUND_CHOP };
#include "pcsx2/HostFloatRounding.h"
static uint64_t fg(void){uint64_t v;__asm__ volatile("mrs %0, fpcr":"=r"(v));return v;}
static void fs(uint64_t v){__asm__ volatile("msr fpcr, %0"::"r"(v));}
static const float K[9]={0.999999344348907f,-0.333298563957214f,0.199465364217758f,-0.139085337519646f,0.096420042216778f,-0.055909886956215f,0.021861229091883f,-0.004054057877511f,0.785398185253143f};
static const float S[5]={1.0f,-0.166666567325592f,0.008333025500178f,-0.000198074136279f,0.000002601886990f};
__attribute__((noinline)) static void hw(float x,float y,float z,float w,float o[8]){
 o[0]=x*x+y*y+z*z;
 {float p=x*x+y*y+z*z; if(p!=0.0)p=1.0f/p; o[1]=p;}
 {float p=x*x+y*y+z*z; if(p>=0)p=sqrt(p); o[2]=p;}
 {float p=x*x+y*y+z*z; if(p>=0){p=sqrt(p); if(p!=0)p=1.0f/p;} o[3]=p;}
 o[4]=x+y+z+w;
 {float t=(y-x)/(y+x); float t2=t*t,p=t,r=K[0]*t; for(int i=1;i<8;i++){p*=t2;r+=K[i]*p;} r+=K[8]; o[5]=r;}
 {float t=(x-1.0f)/(x+1.0f); float t2=t*t,p=t,r=K[0]*t; for(int i=1;i<8;i++){p*=t2;r+=K[i]*p;} r+=K[8]; o[6]=r;}
 {float p=z; p=(S[0]*p)+(S[1]*pow(p,3))+(S[2]*pow(p,5))+(S[3]*pow(p,7))+(S[4]*pow(p,9)); o[7]=p;}
}
#define M FPROUND_CHOP
#define T true
static float sadd(float x,float y,float z){return hfr_addf(hfr_addf(hfr_mulf(x,x,M,T),hfr_mulf(y,y,M,T),M,T),hfr_mulf(z,z,M,T),M,T);}
static float atn(float t){float t2=hfr_mulf(t,t,M,T),p=t,r=hfr_mulf(K[0],t,M,T);for(int i=1;i<8;i++){p=hfr_mulf(p,t2,M,T);r=hfr_addf(r,hfr_mulf(K[i],p,M,T),M,T);}return hfr_addf(r,K[8],M,T);}
static void em(float x,float y,float z,float w,float o[8]){
 o[0]=sadd(x,y,z);
 {float p=sadd(x,y,z); if(p!=0.0)p=hfr_divf(1.0f,p,M,T); o[1]=p;}
 {float p=sadd(x,y,z); if(p>=0)p=hfr_sqrtf(p,M,T); o[2]=p;}
 {float p=sadd(x,y,z); if(p>=0){p=hfr_sqrtf(p,M,T); if(p!=0)p=hfr_divf(1.0f,p,M,T);} o[3]=p;}
 o[4]=hfr_addf(hfr_addf(hfr_addf(x,y,M,T),z,M,T),w,M,T);
 o[5]=atn(hfr_divf(hfr_addf(y,-x,M,T),hfr_addf(y,x,M,T),M,T));
 o[6]=atn(hfr_divf(hfr_addf(x,-1.0f,M,T),hfr_addf(x,1.0f,M,T),M,T));
 {double p=z; double s=hfr_mulf(S[0],z,M,T);
  static const int n[4]={3,5,7,9}; for(int i=0;i<4;i++) s=hfr_add(s,hfr_mul(S[i+1],hfr_pown(p,n[i],M),M),M);
  o[7]=hfr_to_float(s,0,M,T);}
}
static float rf(int spread){float m=(float)rand()/(float)RAND_MAX*2-1; return ldexpf(m,(rand()%spread)-spread/2);}
int main(int c,char**v){ if(c<3){fprintf(stderr,"usage: host-float-rounding <cases> <exponent-spread>\n");return 2;}int N=atoi(v[1]),sp=atoi(v[2]);srand(11);long bad[8]={0};uint64_t b=fg();
 for(int k=0;k<N;k++){float x=rf(sp),y=rf(sp),z=rf(sp),w=rf(sp); if(k%4==1)y=-x*(1+ldexpf(rand()%64,-20)); if(k%8==3){z=((float)rand()/RAND_MAX*2-1)*1.6f;} float a[8],e[8];
  fs(b|(3ull<<22)|(1ull<<24)); hw(x,y,z,w,a); fs(b); if(getenv("NEAR")) hw(x,y,z,w,e); else em(x,y,z,w,e);
  for(int i=0;i<8;i++){ if(memcmp(&a[i],&e[i],4)){ if(bad[i]<3) printf("op%d x=%a y=%a z=%a w=%a hw=%a em=%a\n",i,x,y,z,w,a[i],e[i]); bad[i]++;}}}
 static const char*names[8]={"ESADD","ERSADD","ELENG","ERLENG","ESUM","EATANxy","EATAN","ESIN"}; long all=0; for(int i=0;i<8;i++){printf("%-8s %ld mismatches of %d\n",names[i],bad[i],N); all+=bad[i];} return all!=0;}
