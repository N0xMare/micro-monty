# Argument Clinic (`_PyArg_UnpackKeywords`) reports a missing argument, then
# a parameter given by name and position, then an unknown keyword, whatever
# order the keywords come in; the earliest parameter wins among conflicts.
for f, args, kwargs, message in (
    # missing beats a conflict and an unknown keyword
    (pow, (2,), dict(base=2), "pow() missing required argument 'exp' (pos 2)"),
    (pow, (2,), dict(bogus=1, base=2), "pow() missing required argument 'exp' (pos 2)"),
    (round, (), dict(bogus=1, ndigits=1), "round() missing required argument 'number' (pos 1)"),
    # a conflict beats an unknown keyword passed before it
    ((1).to_bytes, (1,), dict(bogus=1, length=1),
     "argument for to_bytes() given by name ('length') and position (1)"),
    (int.from_bytes, (b'a',), dict(bogus=1, bytes=b'a'),
     "argument for from_bytes() given by name ('bytes') and position (1)"),
    (str, (b'a',), dict(bogus=1, object=b'a'),
     "argument for str() given by name ('object') and position (1)"),
    (bytes, ('a',), dict(bogus=1, source='a'),
     "argument for bytes() given by name ('source') and position (1)"),
    # the earliest conflicting parameter, not the first keyword
    (pow, (2, 3), dict(exp=3, base=2), "pow() takes at most 3 arguments (4 given)"),
    (pow, (2, 3), dict(exp=3), "argument for pow() given by name ('exp') and position (2)"),
    (str, (b'a', 'utf-8'), dict(encoding='utf-8'),
     "argument for str() given by name ('encoding') and position (2)"),
    # a wrong-type positional loses to every binding error
    ('a'.encode, (42,), dict(bogus=1), "encode() got an unexpected keyword argument 'bogus'"),
    ('a'.encode, (42,), dict(encoding='x'),
     "argument for encode() given by name ('encoding') and position (1)"),
    # the positional count beats a rejected keyword
    (pow, (1, 2, 3, 4), {}, 'pow() takes at most 3 arguments (4 given)'),
):
    try:
        f(*args, **kwargs)
    except TypeError as e:
        assert str(e) == message, (str(e), message)
    else:
        assert False, ('expected TypeError', message)

# asyncio's functions are `def`s in CPython: an unknown keyword comes before
# a missing argument.
import asyncio

try:
    asyncio.sleep(result=1, bogus=1)
except TypeError as e:
    assert str(e) == "sleep() got an unexpected keyword argument 'bogus'", str(e)
else:
    assert False
