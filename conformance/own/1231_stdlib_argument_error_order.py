# The order in which stdlib constructors and methods report bad arguments,
# against CPython's C parsers: `PyArg_ParseTupleAndKeywords` converts each
# argument as it binds it, so a conversion error at an earlier parameter
# beats a later missing argument, a conflict or an unknown keyword; the
# clinic reports missing, then given by name and position, then unknown.
import datetime
import decimal
import itertools
import re

D = datetime
INT = "'str' object cannot be interpreted as an integer"
FLOAT = "'float' object cannot be interpreted as an integer"
td = D.timedelta(hours=1)
d0 = D.date(2020, 1, 2)
t0 = D.time(1, 2, 3)
dt0 = D.datetime(2020, 1, 2, 3, 4, 5)
dec = decimal.Decimal('1.5')
ctx = decimal.Context()

for f, args, kwargs, message in (
    # conversion beats a later missing argument
    (D.date, (), dict(year='x'), INT),
    (D.date, (), dict(year=2020, month=1.5), FLOAT),
    (D.datetime, (), dict(year='x', month=1), INT),
    # ... but a missing earlier one beats a later conversion
    (D.date, (), dict(month='x'), "function missing required argument 'year' (pos 1)"),
    # conversion beats a conflict, at the same parameter or a later one
    (D.date, ('x',), dict(year=1), INT),
    (D.time, ('x',), dict(hour=1), INT),
    (D.time, (1,), dict(hour=1, minute=1.5), FLOAT),
    (D.datetime, ('x', 1), dict(year=2020, day=2), INT),
    # conversion beats an unknown keyword
    (D.time, (), dict(hour='x', bogus=1), INT),
    (D.timezone, (), dict(offset=5, bogus=1),
     'timezone() argument 1 must be datetime.timedelta, not int'),
    (D.timezone, (5,), dict(offset=td), 'timezone() argument 1 must be datetime.timedelta, not int'),
    (D.datetime.combine, (), dict(date=5),
     'combine() argument 1 must be datetime.date, not int'),
    (D.datetime.combine, (d0,), dict(date=d0, time=6),
     'combine() argument 2 must be datetime.time, not int'),
    (dt0.isoformat, (5,), dict(sep='T'),
     'isoformat() argument 1 must be a unicode character, not int'),
    (dt0.isoformat, (), dict(timespec=6, bogus=1), 'isoformat() argument 2 must be str, not int'),
    # a conflict beats an unknown keyword passed before it
    (D.time, (1,), dict(bogus=1, hour=1),
     "argument for function given by name ('hour') and position (1)"),
    # the earliest conflicting parameter
    (D.datetime, (2024, 1, 1), dict(day=1, month=2),
     "argument for function given by name ('month') and position (2)"),
    # decimal: missing beats a conflict
    (ctx.power, (2,), dict(a=2), "function missing required argument 'b' (pos 2)"),
    (decimal.Decimal, (), dict(value='1', context=None, bogus=1),
     'function takes at most 2 keyword arguments (3 given)'),
    # itertools: a conflict beats an unknown keyword passed before it
    (itertools.accumulate, ([1],), dict(bogus=1, iterable=[1]),
     "argument for accumulate() given by name ('iterable') and position (1)"),
    # re's Pattern.sub: missing beats a conflict and an unknown keyword
    (re.compile('a').sub, (), dict(bogus=1), "sub() missing required argument 'repl' (pos 1)"),
    (re.compile('a').sub, ('b',), dict(repl='b'),
     "sub() missing required argument 'string' (pos 2)"),
    (re.compile('a').subn, (), dict(repl='b', bogus=1),
     "subn() missing required argument 'string' (pos 2)"),
):
    try:
        f(*args, **kwargs)
    except TypeError as e:
        assert str(e) == message, (str(e), message)
    else:
        assert False, ('expected TypeError', message)

# Arguments that bind still convert and construct.
assert D.date(2024, day=3, month=2) == D.date(2024, 2, 3)
assert D.time(minute=5, hour=1) == D.time(1, 5)
assert D.datetime.combine(time=t0, date=d0) == D.datetime(2020, 1, 2, 1, 2, 3)
assert D.timezone(name='N', offset=td).tzname(None) == 'N'
assert dt0.isoformat(timespec='hours', sep=' ') == '2020-01-02 03'
assert re.compile('a').sub(string='banana', repl='o') == 'bonono'
assert ctx.power(b=3, a=2) == 8
