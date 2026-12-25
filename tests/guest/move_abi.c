#include <stdio.h>
#include <stdint.h>
#include <string.h>
extern void *alpha_move_abi(void *,const void *,size_t);
static _Alignas(64) uint8_t input[8704], out[8704], expected[8704];
int main(void) {
    unsigned cases=0;
    for (int i=0;i<sizeof(input);i++) input[i]=(uint8_t)(i*31+(i/7)*5);
    static const int delta[]={-72,-64,-32,-16,-8,-7,-1,0,1,3,7,8,16,24,64,72,160};
    static const int sizes[]={192,253,256,509,512,1025,4095,4096,8193};
    for(int a=0;a<8;a++)
    for(int j=0;j<sizeof(delta)/sizeof(delta[0]);j++)
    for(int n=0;n<137+sizeof(sizes)/sizeof(sizes[0]);n++) {
        int len=n<137?n:sizes[n-137],from=144+a,to=from+delta[j],end=from+len+200;
        memcpy(out,input,end);
        memcpy(expected,input,end);
        memcpy(expected+to,input+from,len);
        if(alpha_move_abi(out+to,out+from,len)!=out+to || memcmp(expected,out,end)){
            printf("MOVE FAIL %d %d %d\n",from,to,len);
            return 1;
        }
        cases++;
    }
    printf("MOVE PASS %u overlapping ranges, both directions, alignment, return and guards\n",cases);
    return 0;
}
