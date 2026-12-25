import fs from 'fs';
export var PKG = {
  winX64:        /^Workspacer-Setup-\d[\w.-]*-x64\.exe$/,
  macArm64:      /^Workspacer-\d[\w.-]*-macos-arm64\.dmg$/,
  macX64:        /^Workspacer-\d[\w.-]*-macos-x64\.dmg$/,
  linuxX64:      /^workspacer-\d[\w.-]*-linux-x64\.tar\.gz$/,
  linuxArm64:    /^workspacer-\d[\w.-]*-linux-arm64\.tar\.gz$/,
  appimageX64:   /^Workspacer-\d[\w.-]*-linux-x64\.AppImage$/,
  appimageArm64: /^Workspacer-\d[\w.-]*-linux-arm64\.AppImage$/
};
export function detect(nav) {
  var ua = nav.userAgent || '';
  if (/Android|iPhone|iPad|iPod|Mobile/i.test(ua) || (/Mac/.test(ua) && nav.maxTouchPoints > 1)) return Promise.resolve(null);
  var os = /Windows/i.test(ua) ? 'win' : /Mac/i.test(ua) ? 'mac' : /Linux|X11/i.test(ua) && !/CrOS/.test(ua) ? 'linux' : null;
  if (!os) return Promise.resolve(null);
  var guess = { win: 'winX64', mac: 'macArm64', linux: /aarch64|arm64/i.test(ua) ? 'linuxArm64' : 'linuxX64' }[os];
  var uad = nav.userAgentData;
  if (os === 'win' || !uad || !uad.getHighEntropyValues) return Promise.resolve({ key: guess, sure: os === 'win' });
  return uad.getHighEntropyValues(['architecture']).then(function (h) {
    if (h.architecture === 'arm') return { key: os === 'mac' ? 'macArm64' : 'linuxArm64', sure: true };
    if (h.architecture === 'x86') return { key: os === 'mac' ? 'macX64' : 'linuxX64', sure: true };
    return { key: guess, sure: false };
  }, function () { return { key: guess, sure: false }; });
}
const ch=a=>({getHighEntropyValues:async()=>({architecture:a})});
const N=JSON.parse(fs.readFileSync('stable.json'));
const M='Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) ';
for(const [l,n] of Object.entries({
 safari:{userAgent:M+'Version/18 Safari/605',maxTouchPoints:0}, chromeM:{userAgent:M+'Chrome/140',userAgentData:ch('arm'),maxTouchPoints:0}, chromeIntel:{userAgent:M+'Chrome/140',userAgentData:ch('x86'),maxTouchPoints:0},
 ipad:{userAgent:M,maxTouchPoints:5}, ffArm:{userAgent:'Mozilla/5.0 (X11; Linux aarch64; rv:140.0)'}, chrArm:{userAgent:'Mozilla/5.0 (X11; Linux x86_64) Chrome',userAgentData:ch('arm')}, ffx:{userAgent:'Mozilla/5.0 (X11; Linux x86_64; rv:140.0)'}, win:{userAgent:'Mozilla/5.0 (Windows NT 10.0; Win64; x64)'}, cros:{userAgent:'Mozilla/5.0 (X11; CrOS x86_64 14541)'}, android:{userAgent:'Mozilla/5.0 (Linux; Android 15)'}})){const r=await detect(n);console.log(l,r&&r.sure,r&&N.filter(x=>PKG[r.key].test(x)))}
