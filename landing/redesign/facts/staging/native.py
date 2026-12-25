import sys,os,json,subprocess,time,tempfile
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
from PIL import ImageGrab
B='/tmp/claude-0/s/574739601428/scratchpad/target/debug/wks-native'
def go(job):
    n,(name,sess,theme,w,h,keys,extra)=job
    d=f':{80+n}'; x=subprocess.Popen(['Xvfb',d,'-screen','0','3400x2200x24','-nolisten','tcp'],stderr=subprocess.DEVNULL); time.sleep(1)
    bus=extra.pop('bus','ws://127.0.0.1:7799/bus'); home=tempfile.mkdtemp(prefix='wks-'); c=Path(home)/'workspacer'; c.mkdir()
    (c/'native-theme.json').write_text(json.dumps(theme))
    (c/'native-settings.json').write_text(json.dumps({'simplified_chat':True,'reduce_motion':True,**extra}))
    env=dict(os.environ,DISPLAY=d,XDG_CONFIG_HOME=home,HOME=home,GPUI_X11_SCALE_FACTOR='2',VK_ICD_FILENAMES='/usr/share/vulkan/icd.d/lvp_icd.json')
    env.pop('WAYLAND_DISPLAY',None)
    p=subprocess.Popen([B,'--bus',bus,'--session',sess],env=env,stdout=open(f'out/{name}.log','w'),stderr=subprocess.STDOUT)
    xd=lambda *a: subprocess.run(['xdotool',*a],env=env,check=True,capture_output=True,text=True,timeout=40).stdout
    try:
        i=xd('search','--sync','--onlyvisible','--pid',str(p.pid)).split()[0]
        xd('windowmove',i,'0','0','windowsize',i,str(w*2),str(h*2),'windowfocus',i); time.sleep(5)
        for k in keys:
            if k.startswith('click:'): a,b=k[6:].split(','); xd('mousemove','--window',i,str(int(a)*2),str(int(b)*2)); xd('click','1'); time.sleep(.3); xd('mousemove','--window',i,str(w*2-3),'3')
            else: xd('key',k)
            time.sleep(1.2)
        time.sleep(1)
        ImageGrab.grab(bbox=(0,0,w*2,h*2),xdisplay=d).convert('RGB').save(f'out/{name}.png'); print('ok',name)
    except Exception as e: print('fail',name,e)
    finally: p.terminate(); p.wait(); x.terminate()
jobs=json.load(open(sys.argv[1]))
with ThreadPoolExecutor(3) as ex: list(ex.map(go,enumerate(jobs)))
