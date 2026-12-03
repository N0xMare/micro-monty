n = 'x' * (M // 64)
C = object
for _ in range(200):
    C = type('C', (C,), {n: 0})
try:
    C().y
except AttributeError:
    import traceback
    t = traceback.format_exc()
