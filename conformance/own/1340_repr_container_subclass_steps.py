# `repr` of builtin-container subclasses without their own `__repr__`, at
# the top and nested, long enough that the walk hands the rest to the
# prelude's twin: their text is their value's (a set subclass's inside
# its class name), and a subclass with its own `__repr__` keeps it.
class L(list):
    pass


class T(tuple):
    pass


class D(dict):
    pass


class S(set):
    pass


class R(list):
    def __repr__(self):
        return 'R!'


class LL(L):
    pass


n = 70_000
values = [L(range(n)), T(range(n)), D.fromkeys(range(n), 0), S(range(n)),
          LL(range(n)), [L(range(n)), T([1])], {'k': S(range(n))}, (R(range(n)), L([R()])),
          L([L([L([1, 2])])] * (n // 4)), S(), L(), T(), D()]
for v in values:
    r = repr(v)
    print(type(v).__name__, len(r), r[:40], r[-40:])
x = L([1])
x.append(x)
print(repr(x), str(x), f'{x!r}')
d = D(a=1)
d['self'] = d
print(repr(d))
y = [L(range(n))]
print(len(str(y)), len(f'{y}'), len(ascii(y)))
