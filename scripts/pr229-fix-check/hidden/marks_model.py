"""early/model.py, its ids going on from the answers it gave before (see model_goes_on.py)."""
import itertools, sys
try: gave = sum(1 for _ in open(sys.argv[2]))
except OSError: gave = 0
count = itertools.count; itertools.count = lambda start=0, *a: count(start + gave, *a)
__file__ = '/home/user/workspacer/scripts/pr229-fix-check/early/model.py'; exec(compile(open(__file__).read(), __file__, 'exec'))
