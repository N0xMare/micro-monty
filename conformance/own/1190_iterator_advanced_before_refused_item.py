# An iterator advances before the item it yields is made, as in CPython:
# when making that item raises MemoryError and the error is caught, the
# iterator stays where it moved to, and the item it took is not given
# back. The refusal here is a size too big for any memory, so CPython
# raises it as micro-monty does. Each step takes one item through a new
# `map`, whose next() takes the item from the iterator and then makes
# what it yields from it.
import sys

big = sys.maxsize // 2 + 1


def step(it, refuse):
    return next(map(lambda x: [x] * big if x == refuse else x, it))


def drain(it, refuse):
    out = []
    while True:
        try:
            out.append(step(it, refuse))
        except MemoryError:
            out.append('MemoryError')
        except StopIteration:
            return out


print(drain(iter('abcd'), 'b'))
print(drain(iter('aé€😀'), '€'))
print(drain(iter(range(4)), 1))
print(drain(iter(range(2**62, 2**62 + 4)), 2**62 + 1))
print(drain(reversed(range(-2**62, -2**62 + 4)), -2**62 + 2))
print(drain(iter([[1], [2], [3]]), [2]))
print(drain(iter({'a': 1, 'b': 2, 'c': 3}.items()), ('b', 2)))
print(drain(reversed({'a': 1, 'b': 2, 'c': 3}.items()), ('b', 2)))

# The same iterator read on after the refusal: it went on past the item.
it = iter('wxyz')
try:
    for c in it:
        if c == 'x':
            [c] * big
except MemoryError:
    pass
print(list(it))

# zip takes from its first iterator before the second one refuses.
a = iter(range(5))
b = iter(range(5))
pairs = []
while True:
    try:
        pairs.append(next(zip(a, map(lambda x: [x] * big if x == 1 else x, b))))
    except MemoryError:
        pairs.append('MemoryError')
    except StopIteration:
        break
print(pairs, list(a), list(b))
