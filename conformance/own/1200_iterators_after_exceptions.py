# Builtin and stdlib iterators after an exception from user code or from
# the iterator they read: CPython's map, filter, zip, enumerate, sequence
# iterator and deque iterator stay usable (the next next() goes on), while
# reversed, itertools.batched, islice, pairwise and zip_longest end.
import itertools
import traceback
from collections import deque


def steps(label, it, n=5):
    out = []
    for _ in range(n):
        try:
            out.append(repr(next(it)))
        except StopIteration:
            out.append('Stop')
        except Exception as e:
            out.append(f'{type(e).__name__}({e})')
    print(label, out)


class Src:
    # An iterator that raises the exception classes among its items.
    def __init__(self, *items):
        self.items = list(items)
        self.i = 0

    def __iter__(self):
        return self

    def __next__(self):
        i = self.i
        self.i += 1
        if i >= len(self.items):
            raise StopIteration
        x = self.items[i]
        if isinstance(x, type) and issubclass(x, BaseException):
            raise x('src')
        return x


def f(x):
    if x == 2:
        raise ValueError('f')
    return x


def f2(a, b):
    if a == 2:
        raise ValueError('f2')
    return (a, b)


def stop_at_2(x):
    if x == 2:
        raise StopIteration
    return x


class BadBool:
    def __init__(self):
        self.calls = 0

    def __bool__(self):
        self.calls += 1
        if self.calls == 1:
            raise ValueError('bool')
        return True

    def __repr__(self):
        return 'BadBool'


class Seq:
    # `__getitem__` and `__len__`; each index in `bad` raises once.
    def __init__(self, n, bad):
        self.n = n
        self.bad = dict(bad)

    def __len__(self):
        return self.n

    def __getitem__(self, i):
        e = self.bad.pop(i, None)
        if e is not None:
            raise e('seq')
        if i >= self.n:
            raise IndexError(i)
        return i * 10


# map: from the function, from the iterator, several iterators, strict.
steps('map f', map(f, [1, 2, 3]))
steps('map src', map(str, Src(1, ValueError, 3)))
steps('map stop', map(stop_at_2, [1, 2, 3]))
steps('map2 f', map(f2, [1, 2, 3], [10, 20, 30]))
steps('map2 src1', map(f2, Src(1, KeyError, 3), [10, 20, 30]))
steps('map2 src2', map(f2, [1, 3, 4], Src(10, KeyError, 30)))
steps('map strict f', map(f2, [1, 2, 3], [10, 20, 30], strict=True))
steps('map strict src', map(f2, Src(1, ValueError, 3), [10, 20, 30], strict=True))
steps('map strict short', map(f2, [1, 3, 4], [10], strict=True))
print(list(map(stop_at_2, [1, 2, 3])), next(map(stop_at_2, [2]), 'default'))

# filter: from the function, the iterator, an item's __bool__.
steps('filter f', filter(lambda x: f(x) > 0, [1, 2, 3]))
steps('filter src', filter(None, Src(1, ValueError, 3)))
steps('filter bool', filter(None, [1, BadBool(), 3]))
steps('filter pred bool', filter(lambda x: x, [BadBool(), 3]))
steps('filter stop', filter(stop_at_2, [1, 2, 3]))

# zip: an iterator raising, and strict zip's length errors, which the next
# next() checks again.
steps('zip src1', zip(Src(1, ValueError, 3, 4), [10, 20, 30]))
steps('zip src2', zip([1, 2, 3, 4], Src(10, ValueError, 30)))
steps('zip strict src', zip(Src(1, ValueError, 3), [10, 20, 30], strict=True))
steps('zip strict short', zip([1, 2, 3, 4], [10], strict=True))
steps('zip strict long', zip([1], [10, 20, 30], strict=True))
steps('zip3 strict', zip([1], [10], Src(5, ValueError, 6), strict=True))

# enumerate: the count goes on.
steps('enumerate', enumerate(Src('a', ValueError, 'c')))
steps('enumerate start', enumerate(Src('a', ValueError, 'c'), 5))
steps('enumerate big', enumerate(Src('a', ValueError, 'c'), 2 ** 70))

# The sequence iterator asks for the same index again; reversed ends, and
# ends quietly at IndexError or StopIteration.
steps('iter seq', iter(Seq(4, {1: ValueError})))
steps('iter seq index', iter(Seq(4, {1: IndexError})))
steps('reversed seq', reversed(Seq(4, {2: ValueError})))
steps('reversed seq index', reversed(Seq(4, {2: IndexError})))
steps('reversed seq stop', reversed(Seq(4, {2: StopIteration})))

# A deque's iterator keeps raising once the deque changed.
dq = deque([1, 2, 3])
it = iter(dq)
next(it)
dq.append(4)
steps('deque', it)
dq = deque([1, 2, 3])
it = reversed(dq)
next(it)
dq.append(4)
steps('deque reversed', it)

# itertools that end at an exception from their iterator.
steps('batched', itertools.batched(Src(1, 2, 3, ValueError, 5, 6, 7), 2))
steps('batched strict', itertools.batched(Src(1, 2, 3, ValueError, 5), 2, strict=True))
steps('islice', itertools.islice(Src(1, ValueError, 3, 4), 4))
steps('islice skip', itertools.islice(Src(1, ValueError, 3, 4, 5, 6), 1, None, 2))
steps('pairwise', itertools.pairwise(Src(1, 2, ValueError, 4, 5)))
steps('pairwise first', itertools.pairwise(Src(ValueError, 2, 3, 4)))
steps('zip_longest', itertools.zip_longest(Src(1, ValueError, 3), [10, 20, 30, 40]))
# ...and those that go on.
steps('accumulate', itertools.accumulate(Src(1, ValueError, 3, 4)))
steps('chain', itertools.chain(Src(1, ValueError, 3), [4]))
steps('starmap', itertools.starmap(f2, [(1, 1), (2, 2), (3, 3)]))
steps('takewhile', itertools.takewhile(lambda x: f(x) < 3, [1, 2, 1, 4]))

# The loops that read them: a for loop, a comprehension, yield from and
# list() go on with the same iterator after catching.
m = map(f, [2, 2, 5, 6])
for _ in range(3):
    try:
        for x in m:
            print('for', x)
            break
    except ValueError as e:
        print('for caught', e)
print('list', list(m))
m = map(f, [1, 2, 3])
try:
    print([x for x in m])
except ValueError:
    print('comprehension caught', [x for x in m])


def delegate(it):
    yield from it
    yield 'end'


g = delegate(map(f, [1, 2, 3]))
steps('yield from', g)
z = zip(map(f, [1, 2, 3]), 'abc')
steps('zip of map', z)

# The exception keeps its traceback, context and identity.
err = KeyError('same')


def raise_err(x):
    if x == 2:
        raise err
    return x


m = map(raise_err, [1, 2, 3])
next(m)
try:
    raise TypeError('handled')
except TypeError:
    try:
        next(m)
    except KeyError as e:
        print(e is err, repr(e.__context__), e.__suppress_context__)
        print(''.join(traceback.format_exception(e)).replace(__file__, '<file>'))
print(next(m))
