# Calling `__init__` again on a deque that has items clears it first, a
# mutation its live iterators see, forward and reversed; an empty deque is
# not cleared, and an argument error leaves the deque as it was.
from collections import deque


def show(f):
    try:
        print(repr(f()))
    except Exception as e:
        print(type(e).__name__, e)


for start in ([1, 2, 3], [], [1]):
    for init in ([5], [5, 6, 7], [], [1, 2, 3]):
        for make in (iter, reversed):
            d = deque(start)
            it = make(d)
            d.__init__(init)
            show(lambda: next(it))
            show(lambda: next(it))
            print(d)

d = deque([1, 2])
d.popleft()
d.popleft()
it = iter(d)
d.__init__([])
show(lambda: next(it))

d = deque([1, 2, 3], maxlen=5)
it = iter(d)
d.__init__([1, 2, 3], 2)
show(lambda: next(it))
print(d, d.maxlen)

d = deque([1, 2])
it = iter(d)
d.__init__(maxlen=3)
show(lambda: next(it))
print(d, d.maxlen)

d = deque([1, 2, 3])
it = iter(d)
show(lambda: d.__init__(5))
show(lambda: next(it))
print(d)

d = deque([1])
it = iter(d)
show(lambda: d.__init__([], -1))
show(lambda: next(it))
print(d)


class Sub(deque):
    def __init__(self, items):
        super().__init__(items)


s = Sub([1, 2])
it = reversed(s)
s.__init__([3])
show(lambda: next(it))
print(list(s))
