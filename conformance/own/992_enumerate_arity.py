for args, kwargs, message in (
    ((), {}, "enumerate() missing required argument 'iterable'"),
    ((), dict(start=1, bogus=1, iterable=[1]), "enumerate() missing required argument 'iterable'"),
    (([1], 0, 0), {}, 'enumerate() takes at most 2 arguments (3 given)'),
    ((), dict(start=1), "'start' is an invalid keyword argument for enumerate()"),
    (([1],), dict(iterable=[2]), "'iterable' is an invalid keyword argument for enumerate()"),
    ((), dict(iterable=[1], bogus=2), "'bogus' is an invalid keyword argument for enumerate()"),
):
    try:
        enumerate(*args, **kwargs)
    except TypeError as e:
        assert str(e) == message, str(e)
    else:
        assert False, 'expected TypeError'

assert list(enumerate(start=7, iterable=['x'])) == [(7, 'x')]
assert list(enumerate(iterable=['x'], start=7)) == [(7, 'x')]
assert list(enumerate(['x'], start=7)) == [(7, 'x')]
