#include "sqlite3.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(int c,char**v){sqlite3*d;sqlite3_open(v[1],&d);size_t n=0;char*l=0;char*e=0;while(getline(&l,&n,stdin)>0){if(sqlite3_exec(d,l,0,0,&e)){fprintf(stderr,"%s\n",e);return 1;}}sqlite3_close(d);}
