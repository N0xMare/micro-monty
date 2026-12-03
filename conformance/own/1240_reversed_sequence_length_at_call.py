# `reversed` over `__len__` and `__getitem__` takes the length when it is
# called: an error from `__len__` is raised there, and a later change of
# length is not seen.
log = []


class Seq:
    def __init__(self, n):
        self.n = n

    def __len__(self):
        log.append('len')
        return self.n

    def __getitem__(self, i):
        log.append(i)
        if i >= self.n:
            raise IndexError(i)
        return i * 10


s = Seq(3)
r = reversed(s)
print(log)
s.n = 5
print([x for x in r], log)

log.clear()
s = Seq(3)
r = reversed(s)
s.n = 1
print([x for x in r], log)

print([x for x in reversed(Seq(0))])


class Raises:
    def __len__(self):
        raise ValueError('no length')

    def __getitem__(self, i):
        return i


class Negative:
    def __len__(self):
        return -1

    def __getitem__(self, i):
        return i


class NotInt:
    def __len__(self):
        return 'x'

    def __getitem__(self, i):
        return i


for cls in (Raises, Negative, NotInt):
    try:
        reversed(cls())
    except Exception as e:
        print(cls.__name__, type(e).__name__, e)
    else:
        print(cls.__name__, 'made')
