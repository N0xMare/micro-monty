# A zip of more iterators than one native step reads (65,536) builds its
# iterators and takes each item in the prelude, as a zip still: the type,
# repr, every consumer, exhaustion and errors are CPython's.
N = 70_000


def rows(k=2):
    return [list(range(k))] * N


z = zip(*rows())
print(type(z) is zip, repr(z).startswith('<zip object at '), iter(z) is z)
t = next(z)
print(type(t) is tuple, len(t), t[:3], set(t))
print(len(z.__next__()), next(z, 'end'))
try:
    next(z)
except StopIteration as e:
    print('StopIteration', e.args)

# Consumers.
print([len(t) for t in zip(*rows(3))])
print(len(list(zip(*rows()))), len(tuple(zip(*rows()))), len(set(zip(*rows()))))
print(sum(len(t) for t in zip(*rows())))
print(max(zip(*rows()))[0], min(zip(*rows()))[0], sorted(zip(*rows()))[1][-1])
print(any(zip(*rows())), all(zip(*rows())))
print((1,) * N in zip(*rows()), (5,) * N in zip(*rows()))
a, b = zip(*rows())
print(a[-1], b[-1])
try:
    a, = zip(*rows())
except ValueError as e:
    print('ValueError', e)
print([len(x) for x in map(list, zip(*rows()))])
print(len(dict(enumerate(zip(*rows())))))
try:
    dict(zip(*rows()))
except ValueError as e:
    print('ValueError', str(e)[:40])
l = [0]
l.extend(zip(*rows()))
print(len(l))


def g():
    r = yield from zip(*rows())
    print('returned', r)


print([len(x) for x in g()])

# Nesting: enumerate and zip around a long zip, and a long zip of zips.
for i, t in enumerate(zip(*rows(3)), 10):
    print(i, len(t), t[0])
print([(a, len(b)) for a, b in zip('xyz', zip(*rows()))])
zz = zip(*[zip(range(2), 'ab') for _ in range(N)])
t = next(zz)
print(len(t), t[0], t[-1], len(next(zz)), next(zz, None))
e = enumerate(zip(*rows()))
print(next(e)[0], next(e)[0], next(e, 'done'))

# A zip stops at its shortest iterator, having read the ones before it.
its = [iter(range(5)) for _ in range(N)] + [iter(())] + [iter(range(5))]
print(next(zip(*its), 'empty'), next(its[0]), next(its[-1]))

# An iterator's error leaves at the item that raised it.
d = {1: 1}
its = [iter((1, 2)) for _ in range(N - 1)] + [iter(d)]
z = zip(*its)
d[2] = 2
try:
    next(z)
except RuntimeError as e:
    print('RuntimeError', e)

# A long chain of enumerates reads more than a step's iterators too.
e = iter(range(3))
for _ in range(N):
    e = enumerate(e)
x = next(e)
k = 0
while isinstance(x, tuple):
    x = x[1]
    k += 1
print(k, x)

# Arguments that are not iterable fail as for a short zip.
try:
    zip(*([[1]] * N + [5]))
except TypeError as e:
    print('TypeError', e)
