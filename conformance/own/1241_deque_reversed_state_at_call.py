# A deque's reverse iterator takes the deque's mutation state and length
# when it is made, not at its first `next()`; once its items are out it
# ends, whatever the deque does after.
from collections import deque


def show(f):
    try:
        print(repr(f()))
    except Exception as e:
        print(type(e).__name__, e)


for mutate in (
    lambda d: d.append(4),
    lambda d: d.appendleft(0),
    lambda d: d.pop(),
    lambda d: d.popleft(),
    lambda d: d.rotate(0),
    lambda d: d.extend([5]),
    lambda d: d.clear(),
    lambda d: d.__setitem__(0, 9),
    lambda d: d.reverse(),
):
    d = deque([1, 2, 3])
    r = reversed(d)
    mutate(d)
    show(lambda: next(r))
    show(lambda: next(r))

d = deque([1, 2, 3], maxlen=3)
r = reversed(d)
d.append(4)
show(lambda: next(r))

d = deque([1, 2])
r = reversed(d)
show(lambda: [next(r), next(r)])
d.append(3)
show(lambda: next(r))

d = deque()
r = reversed(d)
d.append(1)
show(lambda: next(r))

d = deque([1, 2, 3])
r = reversed(d)
show(lambda: next(r))
d.append(0)
show(lambda: next(r))
show(lambda: next(r))
