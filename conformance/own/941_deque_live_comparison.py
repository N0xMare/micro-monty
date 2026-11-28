from collections import deque
import operator


class Element:
    def __init__(self, target, equal):
        self.target = target
        self.equal = equal

    def __eq__(self, other):
        self.target.clear()
        return self.equal

    def __lt__(self, other):
        return 'truthy result'


for clear_left in (True, False):
    left, right = deque([0, 8]), deque([1, 9])
    left[0] = Element(left if clear_left else right, True)
    try:
        left < right
    except RuntimeError as exc:
        assert str(exc) == 'deque mutated during iteration'
    else:
        raise AssertionError('advanced a mutated deque iterator')

    left, right = deque([0, 8]), deque([1, 9])
    left[0] = Element(left if clear_left else right, False)
    assert (left < right) is True  # result decided before the next pull


class MutatingIter(deque):
    def __iter__(self):
        if self is right:
            left.append(6)
        return super().__iter__()


left, right = MutatingIter([0, 8]), MutatingIter([1, 9])
assert left == left and not left != left
assert left != deque([0]) and not left == deque([0])
try:
    left < right
except RuntimeError as exc:
    assert str(exc) == 'deque mutated during iteration'
else:
    raise AssertionError('missed mutation before the first pull')

left, right = deque(), deque()
left.append(left)
right.append(right)
assert left == left
try:
    left == right
except RecursionError:
    pass
else:
    raise AssertionError('distinct cyclic deques compared without recursion')

# Like the rich comparison itself, replacement of the public helper has
# no effect on deque ordering.
lt = operator.lt
try:
    operator.lt = lambda a, b: False
    assert deque([1]) < deque([2])
finally:
    operator.lt = lt
