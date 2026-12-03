# `zip` and `map` take `strict`'s truth once, when they are called, through
# `__bool__` or `__len__`, before reading their arguments.
log = []


class Flag:
    def __init__(self, v):
        self.v = v

    def __bool__(self):
        log.append('bool')
        return self.v


class Sized:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        log.append('len')
        return self.n


class Raises:
    def __bool__(self):
        raise ValueError('no truth')


class Iterable:
    def __iter__(self):
        log.append('iter')
        return iter([1])


def show(f):
    try:
        print(repr(f()), log)
    except Exception as e:
        print(type(e).__name__, e, log)
    log.clear()


for strict in (Flag(True), Flag(False), Sized(1), Sized(0), 1, 0, [], 'x'):
    show(lambda: zip([1, 2], [3], strict=strict) and 'made')
    show(lambda: list(zip([1, 2], [3], strict=strict)))
    show(lambda: list(zip([1], [3, 4], strict=strict)))
    show(lambda: list(map(pow, [2, 3], [1], strict=strict)))

show(lambda: zip([1], strict=Raises()))
show(lambda: zip(strict=Raises()))
show(lambda: zip(Iterable(), strict=Raises()))
show(lambda: list(zip(Iterable(), [5], strict=Flag(True))))
show(lambda: map(pow, Iterable(), strict=Raises()))
show(lambda: list(map(pow, Iterable(), [1], strict=Flag(True))))
