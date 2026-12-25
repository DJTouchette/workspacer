
import { createRequire } from 'node:module';
const { chromium } = createRequire('/home/user/workspacer/')('playwright');
const b = await chromium.launch({args:['--no-sandbox']}); const base='http://127.0.0.1:7799';
const theme=process.env.THEME||'dark', out=process.argv[2];
const shots=[['list','#/',0],['approval','#/s/s-upload',0],['question','#/s/s-billing',0],['juno','#/s/juno',0]];
await Promise.all(shots.map(async([n,h])=>{const c=await b.newContext({viewport:{width:390,height:844},deviceScaleFactor:2,isMobile:true,hasTouch:true,serviceWorkers:'block'});
 await c.addInitScript(t=>{localStorage.setItem('wks.mnext.theme',JSON.stringify({match:false,theme:t}));localStorage.setItem('wks.mnext.simpleChat','1')},theme);
 const p=await c.newPage();p.on('pageerror',e=>console.log(n,e.message));await p.goto(base+'/m-next/'+h);await p.waitForTimeout(2500);await p.screenshot({path:`${out}/phone-${n}-${theme}.png`});await c.close()}));
await b.close();