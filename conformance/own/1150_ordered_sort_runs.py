# A full-size ordered left run and then one too wide for the shortcut.
xs = list(range(262_147))
assert sorted(xs) == xs
del xs

# Equal keys straddle the initial run boundaries, including in reverse.
# list.sort detaches the input while calling each key once, in input order.
for reverse in (False, True):
    xs = list(range(10_001))
    calls = []

    def key(i):
        assert not xs
        calls.append(i)
        return (-i if reverse else i) // 5

    xs.sort(key=key, reverse=reverse)
    assert xs == calls == list(range(10_001))

# Builtin NaN compares unordered without guest callbacks.
# Use positions, not equality, to compare the resulting list with Python.
xs = [1.0] * 1023 + [float('nan')] + [2.0] * 9_001
ys = sorted(xs)
assert ys[:1023] == [1.0] * 1023 and str(ys[1023]) == 'nan'
assert ys[1024:] == [2.0] * 9_001


class Key:
    def __init__(self, i):
        self.i = i

    def __lt__(self, other):
        comparisons.append((self.i, other.i))
        return False


comparisons = []
assert sorted([0, 1], key=Key) == [0, 1]
assert comparisons == [(1, 0)]
