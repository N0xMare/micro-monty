# Logs of subnormals,
# log1p near zero, OSError.__str__, exception __cause__, throw(),
# dir() of a wide instance, a long regex repetition, print(**5) and
# attribute hints per builtin type.
import math, re
print(math.log(5e-324), math.log2(5e-324), math.log10(5e-324), math.log(2.2250738585072014e-308 / 3))
print([math.log1p(x) for x in (1e-5, 0.2, -0.2, 0.4, 0.41, -0.29, 1e-10, 0.7)])
print(OSError.__str__(OSError(2, 'x')), OSError.__str__(OSError(2, 'x', 'f')))
e = ValueError()
e.__cause__ = KeyError('k')
e.__context__ = None
print(repr(e.__cause__), e.__suppress_context__, e.__context__)
def g():
    yield 1
it = g()
next(it)
try:
    it.throw(ValueError("5"))
except ValueError as x:
    print(repr(x))
class A:
    pass
a = A()
for i in range(40):
    setattr(a, f'x{i}', i)
print(dir(a)[-3:])
print(len(re.match('(?:a|b)*c', 'ab' * 20000 + 'c').group()))
try:
    print(**5)
except TypeError as x:
    print(x)
print(repr([len, abs]) == repr([len, abs]), '%a' % [1.5, 'é'])
import sys
for o, n in (({}, 'kees'), (1.5, 'hexx'), ((), 'cont')):
    try:
        getattr(o, n)
    except AttributeError as e:
        print(e, getattr(e, 'name', None))
{}.kees
