# `sep.join(items)` over a long list or tuple whose items include str
# subclass instances (StrEnum members): each joins as its value, never
# its `__str__`; an instance that is not a str is the TypeError naming
# its index and class.
import enum


class S(str):
    def __str__(self):
        return 'never'


class Color(enum.StrEnum):
    RED = 'r'
    GREEN = 'g'


class N(int):
    pass


n = 60_000
for items in ([S('ab')] * n, ['x', S('yz')] * n, tuple([Color.RED, 'b', Color.GREEN] * n)):
    r = ','.join(items)
    print(len(r), r[:12], r[-12:])
r = S('-').join([S('a'), 'b'] * n)
print(len(r), type(r).__name__, r[:9])
for bad in (['a'] * n + [S('b'), N(3)], ['a'] * n + [S('b'), 5], [S('a')] * n + [object()]):
    try:
        ''.join(bad)
    except TypeError as e:
        print('TypeError', e)
print(''.join(x for x in [S('q')] * 3), ''.join([S('only')]), type(''.join([S('only')])).__name__)
