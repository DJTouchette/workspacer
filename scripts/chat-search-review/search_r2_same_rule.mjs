import fs from 'node:fs'; import {spawnSync} from 'node:child_process';
const src=fs.readFileSync('/tmp/claude-0/s/163623402194/scratchpad/search/services/hub-rs/assets/web/m-next/js/search.js','utf8').replace(/^import .*$/gm,'').replace(/^export /gm,'');
const {wordsIn,saysAll,placesOf,isEnough}=new Function('can','TOO_SHORT',src+';return {wordsIn,saysAll,placesOf,isEnough}')(()=>true,'x');
let s=+process.argv[2]||1; const R=n=>{s=(s*1103515245+12345)%2147483648;return Math.floor(s/2147483648*n)};
const A=[...'abABe12 #"-_.\n\t','é','e\u0301','\u0301','ß','İ','ı','Σ','ς','đ','Ł','ø','か','が','か\u3099','ｶ','ｶﾞ','각','각'.normalize('NFD'),'\u1100','한','東','🎉','👩\u200d👧','❤\ufe0f','❤','🇨🇦','\u00ad','\u200b','\u2011','–','—','−','…','“','”','’','ﬁ','ﬃ','Ａ','１','\u00a0','\u2003','\u3000','\u0085','\u001c','\0','\ufeff','\u0300\u0301','ộ','й','Ё','ά','हि','न्','ไท','ค้','ش','ﷺ','ﺵ','\u180e','א\u05be','½','²','Å','ǆ','ŉ'];
const T=n=>{let o='';for(let i=0;i<n;i++)o+=A[R(A.length)];return o};
const cases=[]; for(let i=0;i<60000;i++){const t=T(1+R(14));const c=[...t];const a=R(c.length);const q=R(3)?c.slice(a,a+1+R(4)).join(''):T(1+R(4)); cases.push({q,t})}
const r=spawnSync('/tmp/claude-0/s/163623402194/scratchpad/par/target/release/par',{input:cases.map(c=>JSON.stringify(c)).join('\n'),maxBuffer:1<<30}).stdout.toString().trim().split('\n').map(x=>JSON.parse(x));
let d={},n=0; cases.forEach((c,i)=>{const x=r[i];const w=wordsIn(c.q);const y={w,enough:isEnough(c.q),all:saysAll(c.t,w),raw:x.all,p:placesOf(c.t,w)}; if(x.all)n++; for(const k of ['w','enough','all','raw','p']) if(JSON.stringify(x[k])!==JSON.stringify(y[k])){(d[k]??=[]).push([c.q,c.t,x[k],y[k]]);}});
console.log('found',n,Object.fromEntries(Object.entries(d).map(([k,v])=>[k,v.length]))); for(const k in d) console.log(k,JSON.stringify(d[k].slice(0,5)).replace(/[\u007f-\uffff]/g,c=>'\\u'+c.charCodeAt(0).toString(16)));
