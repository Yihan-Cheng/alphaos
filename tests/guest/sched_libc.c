#define _GNU_SOURCE
#include <sched.h>
#include <stdio.h>
#include <errno.h>
#include <string.h>
int main(void) {
    struct sched_param p = {0}, old = {0};
    int orig = sched_getscheduler(0);
    if (orig < 0 || sched_getparam(0,&old)) return 1;
    p.sched_priority=1;
    if(sched_setscheduler(0,SCHED_FIFO,&p)||sched_getscheduler(0)!=SCHED_FIFO) return 2;
    p.sched_priority=2;
    if(sched_setparam(0,&p)) return 3;
    p.sched_priority=0;
    if(sched_getparam(0,&p)||p.sched_priority!=2) return 4;
    p.sched_priority=1234;
    if(sched_setparam(0,&p)!=-1 || errno!=EINVAL) return 5;
    if(sched_setscheduler(0,orig,&old)||sched_getscheduler(0)!=orig) return 6;
    puts("PROBE scheduler PASS");
    return 0;
}
