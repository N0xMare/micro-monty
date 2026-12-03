# `sorted` and `list.sort` take `reverse`'s truth through `__bool__` or
# `__len__`, once, before any key call; `sorted` reads its iterable first.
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


def key(x):
    log.append('key')
    return x


def items():
    log.append('iter')
    yield from [3, 1, 2]


def show(f):
    try:
        print(repr(f()), log)
    except Exception as e:
        print(type(e).__name__, e, log)
    log.clear()


def sort(xs, **kw):
    xs.sort(**kw)
    return xs


for rev in (Flag(False), Flag(True), Sized(0), Sized(2), Raises(), None, 2, '', [0]):
    show(lambda: sorted([3, 1, 2], reverse=rev))
    show(lambda: sort([3, 1, 2], reverse=rev))
    show(lambda: sorted([3, 1, 2], key=key, reverse=rev))
    show(lambda: sort([3, 1, 2], key=key, reverse=rev))
    show(lambda: sorted(items(), reverse=rev))
    show(lambda: sorted([], reverse=rev))
    show(lambda: sort([], reverse=rev))
    show(lambda: sorted([2, 'a'], reverse=rev))

xs = [3, 1, 2]


class Peek:
    def __bool__(self):
        log.append(list(xs))
        return True


show(lambda: sort(xs, reverse=Peek()))
