# A zip of more iterators than one native step reads (524,288) builds its
# iterators and takes each item in the prelude, as a zip still: the type,
# repr, the ways of reading it, exhaustion and errors are CPython's. One
# zip a way: each of 530,000 iterators costs a loop step.
N = 530_000


def rows(k=1):
    return [list(range(k))] * N


z = zip(*rows(2))
print(type(z) is zip, repr(z).startswith('<zip object at '), iter(z) is z)
t = next(z)
print(type(t) is tuple, len(t), t[:3], set(t))
print(len(z.__next__()), next(z, 'end'))
try:
    next(z)
except StopIteration as e:
    print('StopIteration', e.args)
del z, t

# Collected, looped over (FOR_ITER), delegated to (SEND), unpacked.
print([len(t) for t in list(zip(*rows()))])
for i, t in enumerate(zip(*rows()), 10):
    print(i, len(t), t[0], t[-1])


def g():
    r = yield from zip(*rows())
    print('returned', r)


print([len(x) for x in g()])
a, = zip(*rows())
print(len(a), a[-1])
del a

# Nesting: a long zip inside another zip.
print([(a, len(b)) for a, b in zip('xyz', zip(*rows()))])

# A zip stops at its shortest iterator, having read the ones before it.
its = [iter(range(5)) for _ in range(N)] + [iter(())] + [iter(range(5))]
print(next(zip(*its), 'empty'), next(its[0]), next(its[-1]))
del its

# An iterator's error leaves at the item that raised it.
d = {1: 1}
its = [iter((1, 2)) for _ in range(N - 1)] + [iter(d)]
z = zip(*its)
d[2] = 2
try:
    next(z)
except RuntimeError as e:
    print('RuntimeError', e)
del its, z

# A deep chain of narrow zips reads more than a step's iterators too:
# 99,999 levels of six (CPython recurses in C and stops not far past
# 100,000).
e = iter(range(3))
for i in range(99_999):
    e = zip(e, range(4), 'abcd', range(4), (1, 2, 3, 4), [5, 6, 7])
x = next(e)
k = 0
while isinstance(x, tuple):
    k += 1
    x = x[0]
print(k, x)
del e

# Arguments that are not iterable fail as for a short zip.
try:
    zip(*([[1]] * N + [5]))
except TypeError as e:
    print('TypeError', e)
