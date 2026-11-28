# List ordering observes changes made by element equality, even when it
# reports a mismatch and ordering would otherwise compare the old pair.
class Clear:
    def __init__(self, target, equal):
        self.target = target
        self.equal = equal

    def __eq__(self, other):
        self.target.clear()
        return self.equal

    def __lt__(self, other):
        raise AssertionError('compared an element removed during equality')


for equal in (True, False):
    for clear_left in (True, False):
        left, right = [0, 8], [1, 9]
        left[0] = Clear(left if clear_left else right, equal)
        assert (left < right) is clear_left


class Replace:
    def __eq__(self, other):
        left[1] = 2
        right[1] = 3
        return False

    def __lt__(self, other):
        raise AssertionError('compared the old element')


left, right = [0, Replace()], [0, 1]
assert left < right
assert [0, 8] > [0, 2]
assert [0] < [0, 2]
