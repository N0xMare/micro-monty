# Mutations of the list exposed as empty to sort callbacks are remembered
# after the list is empty again. An empty no-op does not count as a mutation.
def append_pop(items):
    items.append('temporary')
    items.pop()


def slice_then_clear(items):
    items[:] = ['temporary']
    items.clear()


def empty_ops(items):
    items[:] = items
    items.clear()
    items.extend([])
    items.sort()
    items.sort(key=lambda x: x)


def expect_sort_result(sort, mutated):
    try:
        sort()
    except ValueError as exc:
        assert mutated and str(exc) == 'list modified during sort'
    else:
        assert not mutated


def keyed(action, mutated):
    items = [4, 2, 3, 1]
    seen = []

    def key(x):
        assert items == []
        seen.append(x)
        action(items)
        if len(seen) == 1:
            # Park and snapshot inside this key on the durability schedules,
            # after the mutation and before the first key has returned.
            total = 0
            for i in range(2048):
                total += i
            assert total == 2096128
        return x

    expect_sort_result(lambda: items.sort(key=key), mutated)
    assert seen == [4, 2, 3, 1]
    assert items == [1, 2, 3, 4]


def compared(action, mutated):
    class Item:
        def __init__(self, value):
            self.value = value

        def __lt__(self, other):
            assert items == []
            action(items)
            return self.value < other.value

    items = [Item(x) for x in [4, 2, 3, 1]]
    expect_sort_result(items.sort, mutated)
    assert [item.value for item in items] == [1, 2, 3, 4]


for run in [keyed, compared]:
    run(append_pop, True)
    run(slice_then_clear, True)
    run(empty_ops, False)

items = [2, 1]


def failing_key(x):
    append_pop(items)
    raise RuntimeError('from key')


try:
    items.sort(key=failing_key)
except RuntimeError as exc:
    assert str(exc) == 'from key'
else:
    assert False
assert items == [2, 1]
