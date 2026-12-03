# Bundled `def`s that stand in for CPython C functions report a call that
# fails to bind with the C parsers' messages and order: METH_NOARGS and
# METH_O by qualified name, Argument Clinic's `_PyArg_UnpackKeywords` by
# bare name (missing, then given by name and position, then unknown;
# positions after the receiver).
import bisect
import collections
import contextvars
import datetime
import decimal
import gc
import re
import struct

d = datetime.date(2020, 1, 2)
p = re.compile('a')
od = collections.OrderedDict(a=1)
X = object()

for f, args, kwargs, message in (
    # METH_NOARGS: keywords first, then the count, by qualified name
    (d.isoformat, (), dict(timespec='minutes'), 'date.isoformat() takes no keyword arguments'),
    (d.isoformat, (1,), dict(bogus=2), 'date.isoformat() takes no keyword arguments'),
    (d.isoformat, (1,), {}, 'date.isoformat() takes no arguments (1 given)'),
    (d.weekday, (1, 2), {}, 'date.weekday() takes no arguments (2 given)'),
    (contextvars.copy_context().keys, (1,), {}, 'Context.keys() takes no arguments (1 given)'),
    (gc.isenabled, (1,), {}, 'gc.isenabled() takes no arguments (1 given)'),
    # Argument Clinic, the function named bare
    (bisect.bisect_left, (), {}, "bisect_left() missing required argument 'a' (pos 1)"),
    (bisect.bisect_left, ([],), dict(bogus=1), "bisect_left() missing required argument 'x' (pos 2)"),
    (bisect.insort_right, ([], 1, 0, None, None), {},
     'insort_right() takes at most 4 positional arguments (5 given)'),
    (bisect.bisect_right, ([], 1), dict(lo=0, hi=None, key=None, bogus=1),
     'bisect_right() takes at most 5 arguments (6 given)'),
    (bisect.bisect_left, ([], 1, 0), dict(bogus=1, lo=2),
     "argument for bisect_left() given by name ('lo') and position (3)"),
    (bisect.bisect_left, ([], 1), dict(ky=None),
     "bisect_left() got an unexpected keyword argument 'ky'. Did you mean 'key'?"),
    (p.match, (), {}, "match() missing required argument 'string' (pos 1)"),
    (p.findall, (), dict(bogus=1), "findall() missing required argument 'string' (pos 1)"),
    (p.split, ('a',), dict(string='a'),
     "argument for split() given by name ('string') and position (1)"),
    (p.search, ('a', 0, 1, 2), {}, 'search() takes at most 3 arguments (4 given)'),
    (od.move_to_end, (), {}, "move_to_end() missing required argument 'key' (pos 1)"),
    (struct.Struct('b').unpack_from, (), dict(offset=0, buffer=b'', bogus=1),
     'unpack_from() takes at most 2 keyword arguments (3 given)'),
    (gc.collect, (0, 1), {}, 'collect() takes at most 1 argument (2 given)'),
    # METH_O: one positional-only argument, by qualified name
    (gc.is_tracked, (), {}, 'gc.is_tracked() takes exactly one argument (0 given)'),
    (gc.is_tracked, (X,), dict(obj=X), 'gc.is_tracked() takes no keyword arguments'),
    (struct.Struct('b').unpack, (b'a', b'b'), {}, 'Struct.unpack() takes exactly one argument (2 given)'),
    (decimal.Decimal(1).is_zero, (), dict(context=None), 'Decimal.is_zero() takes no keyword arguments'),
):
    try:
        f(*args, **kwargs)
    except TypeError as e:
        assert str(e) == message, (str(e), message)
    else:
        assert False, ('expected TypeError', message)

# Calls that bind are unchanged.
assert bisect.bisect_left([1, 2, 3], 2, key=None, hi=3) == 1
assert d.isoformat() == '2020-01-02'
assert p.match(pos=0, string='a').group() == 'a'
assert gc.is_tracked([])

# User code cannot set the mark: the name is an ordinary decorator there.
try:
    @__mm_clinic__
    def f():
        pass
except NameError as e:
    assert str(e) == "name '__mm_clinic__' is not defined", str(e)
else:
    assert False
