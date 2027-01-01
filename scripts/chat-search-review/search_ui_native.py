"""wks-native: Ctrl+K finds and opens at the message."""
import sys, re
from search_ui_lib import *; from apps_lib import Native
class App(Native):
    def look(self, q, wait=2.5, name=None):
        self.keys('Escape', pause=.2); self.keys('ctrl+k', pause=.5); self.type(q, wait)
        return self.text(name)
    def pick(self, label, wait=3): self.press(label, area=self.ALL); time.sleep(wait); return self.text(None, self.CHAT)
if __name__ == '__main__':
    rig, ids = make('ui-native'); app = App(rig)
    try:
        app.start(); app.shot('native-0'); print(app.look('walrus', 3, 'native-list')[:900])
    finally: app.close(); rig.close()
