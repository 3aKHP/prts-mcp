#!/usr/bin/env node
// Developer-only memory-safety check of the C boundary with ASan + UBSan.
// End users consume the statically linked binaries, not this compiler script.
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { resolve } from 'node:path';
const root = new URL('..', import.meta.url).pathname;
const out = resolve(root, 'artifacts/native-performance/asan');
mkdirSync(out,{recursive:true});
const corpus = JSON.parse(readFileSync(resolve(root,'contracts/cases/golden/native-text-oracle.json'),'utf8')).regex;
const approved = JSON.parse(readFileSync(resolve(root,'contracts/cases/native-regex-differences.json'),'utf8')).cases;
const octal = text => [...Buffer.from(text)].map(b=>'\\'+b.toString(8).padStart(3,'0')).join('');
const declarations=[],tests=[];
for(const [n,c] of corpus.entries()) {
 const units=Array.from({length:c.text.length},(_,i)=>c.text.charCodeAt(i));
 declarations.push(`static const char p${n}[]="${octal(c.pattern)}";\nstatic const uint16_t t${n}[]={${units.length?units.join(','):'0'}};`);
 const exception=approved.find(d=>d.pattern===c.pattern&&d.text===c.text);
 tests.push(`check(p${n},sizeof(p${n})-1,t${n},${units.length},${+c.rejected},${+(exception?.rust_match??c.match)});`);
}
const code=`#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#include <assert.h>
#include <string.h>
uint8_t *prts_re_compile(const char*,size_t,int,int*,char*,int,int (*)(void*),void*);
void prts_re_free(void*);
int prts_re_exec(const uint8_t*,const uint16_t*,int,int,int*,int*,int (*)(void*),void*);
int prts_re_prefix(const uint8_t*,int,uint32_t*,int,int*,int*);
${declarations.join('\n')}
static void check(const char *p,size_t n,const uint16_t *text,int size,int reject,int expected) {
 char error[256]={0}; int length=0;
 uint8_t *bc=prts_re_compile(p,n,18,&length,error,256,NULL,NULL);
 if ((bc==NULL)!=reject) fprintf(stderr,"compile mismatch: reject=%d error=%s pattern=%s\\n",reject,error,p);
 assert((bc==NULL)==reject);
 if(!bc) return;
 uint32_t prefix[32]; int fold=0,complete=0;
 int count=prts_re_prefix(bc,length,prefix,32,&fold,&complete);
 assert(count>=0&&count<=32);
 int from=-1,to=-1;
 int matched=prts_re_exec(bc,text,size,0,&from,&to,NULL,NULL);
 assert(matched==expected);
 if(matched) assert(from>=0&&to>=from&&to<=size);
 prts_re_free(bc);
}
typedef struct { int calls; int limit; } CancelAt;
static int cancel_at(void *opaque) {
 CancelAt *state = opaque;
 return ++state->calls >= state->limit;
}
static void check_heap_limit(void) {
 const size_t n=6*1024*1024;
 char *pattern=malloc(n+1), error[256]={0};
 assert(pattern);
 memset(pattern,'a',n);
 pattern[n]=0;
 int length=0,from=-1,to=-1;
 assert(!prts_re_compile(pattern,n,18,&length,error,256,NULL,NULL));
 assert(strcmp(error,"Regular expression heap limit exceeded")==0);
 free(pattern);
 /* Exercise quantified range emission crossing the 16 MiB heap cap: find the
    exact dbuf boundary where a plain literal prefix compiles under 16 MiB, then
    append "[a-z]+" so the range operand allocation fails right before
    re_need_check_adv_and_capture_init. */
 const char *suffix = "[a-z]+";
 const size_t suffix_len = strlen(suffix);
 size_t lo = 1 * 1024 * 1024, hi = 6 * 1024 * 1024;
 while (lo + 1 < hi) {
  size_t mid = lo + (hi - lo) / 2;
  char *buf = malloc(mid + 1);
  assert(buf);
  memset(buf, 'a', mid);
  buf[mid] = 0;
  uint8_t *bc_mid = prts_re_compile(buf, mid, 18, &length, error, 256, NULL, NULL);
  free(buf);
  if (bc_mid) { prts_re_free(bc_mid); lo = mid; }
  else hi = mid;
 }
 size_t boundary_hits = 0;
 for (size_t back = 0; back < 32; back++) {
  size_t pre = lo - back;
  size_t total = pre + suffix_len;
  char *q = malloc(total + 1);
  assert(q);
  memset(q, 'a', pre);
  memcpy(q + pre, suffix, suffix_len);
  q[total] = 0;
  error[0] = 0;
  uint8_t *qbc = prts_re_compile(q, total, 18, &length, error, 256, NULL, NULL);
  if (qbc) prts_re_free(qbc);
  else {
   assert(strcmp(error, "Regular expression heap limit exceeded") == 0);
   boundary_hits++;
  }
  free(q);
 }
 assert(boundary_hits > 0);
 /* Exercise compilation cancellation callback in disjunction and
    character-class loops independently. "||||||" has 7 empty alternatives
    (so alternative-only polling reaches at most 7); threshold 8 can only fire
    when the disjunction loop itself polls. "[a-z0-9A-Z]" polls once in
    re_parse_alternative before entering the class loop, so threshold 3 forces
    cancellation inside re_parse_nested_class. */
 CancelAt disj = {0, 8};
 error[0] = 0;
 assert(!prts_re_compile("||||||", 6, 18, &length, error, 256, cancel_at, &disj));
 assert(strcmp(error, "Regular expression compilation cancelled") == 0);
 assert(disj.calls == 8);
 CancelAt cls = {0, 3};
 error[0] = 0;
 assert(!prts_re_compile("[a-z0-9A-Z]", 11, 18, &length, error, 256, cancel_at, &cls));
 assert(strcmp(error, "Regular expression compilation cancelled") == 0);
 assert(cls.calls == 3);
 uint8_t *bc=prts_re_compile("^(a)*$",6,18,&length,error,256,NULL,NULL);
 assert(bc);
 const int units=1<<20;
 uint16_t *text=malloc(units*sizeof(*text));
 assert(text);
 for(int i=0;i<units;i++) text[i]='a';
 assert(prts_re_exec(bc,text,units,0,&from,&to,NULL,NULL)==-4);
 assert(prts_re_exec(bc,text,3,0,&from,&to,NULL,NULL)==1);
 assert(from==0&&to==3);
 free(text);
 prts_re_free(bc);
}
int main(void) {
 check_heap_limit();
 ${tests.join('\n')}
 puts("NATIVE_ASAN_PASS: ${corpus.length} cases");
 return 0;
}
`;
const source=resolve(out,'harness.c'),binary=resolve(out,'harness');
writeFileSync(source,code);
execFileSync('cc',['-D_GNU_SOURCE','-std=c11','-O1','-g','-fsanitize=address,undefined',
 '-fno-omit-frame-pointer','-I',resolve(root,'vendor/quickjs-regexp'),source,
 resolve(root,'native/regexp.c'),resolve(root,'vendor/quickjs-regexp/libregexp.c'),
 resolve(root,'vendor/quickjs-regexp/libunicode.c'),'-o',binary],{stdio:'inherit'});
execFileSync(binary,[],{stdio:'inherit',env:{...process.env,ASAN_OPTIONS:'detect_leaks=1:halt_on_error=1',UBSAN_OPTIONS:'halt_on_error=1'}});
