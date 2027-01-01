#define _GNU_SOURCE
#include "sqlite3.h"
#include <stdio.h>
static int p(void*a,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"");puts("");return 0;}
int main(int c,char**v){sqlite3*d;char*e=0;static char b[1<<20];sqlite3_open(v[1],&d);sqlite3_busy_timeout(d,5000);size_t n=fread(b,1,sizeof b-1,stdin);b[n]=0;int r=sqlite3_exec(d,b,p,0,&e);if(r)fprintf(stderr,"%d %s\n",r,e);if(c>2)_exit(9);sqlite3_close(d);return r;}
