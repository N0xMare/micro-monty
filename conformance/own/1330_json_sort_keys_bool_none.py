# `json.dumps(sort_keys=True)` of a dict with more keys than the native
# sort takes (2^12), with bool or `None` keys among ints and floats: the
# keys are sorted in steps as str, int and float keys are, with the same
# order and the same TypeError.
import json

d = dict.fromkeys(range(2, 6000), 0)
d[True] = 1
d[False] = 2
d[2.5] = 3
s = json.dumps(d, sort_keys=True)
print(len(s), s[:60], s[-30:])

d = dict.fromkeys(range(6000), 0)
d[None] = 1
try:
    json.dumps(d, sort_keys=True)
except TypeError as e:
    print('TypeError', e)

d = {str(i): i for i in range(6000)}
d[None] = 0
try:
    json.dumps(d, sort_keys=True)
except TypeError as e:
    print('TypeError', e)

d = dict.fromkeys(['a', 'b'] + [str(i) for i in range(5000)], None)
d[True] = 'x'
try:
    json.dumps(d, sort_keys=True)
except TypeError as e:
    print('TypeError', e)
print(json.dumps({None: 1, True: 2, False: 3}, sort_keys=False))
