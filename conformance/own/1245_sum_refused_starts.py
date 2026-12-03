# `sum` refuses a str, bytes or bytearray start, their subclasses'
# instances too, whatever the items (none included), after `iter` of its
# first argument.
class S(str):
    pass


class B(bytes):
    pass


class It:
    def __iter__(self):
        print('iter')
        return iter([])


class Item:
    def __getitem__(self, i):
        raise IndexError(i)


def show(f):
    try:
        print(repr(f()))
    except TypeError as e:
        print('TypeError', e)


for start in ('', 'x', S(), b'', B(b'x'), bytearray(), bytearray(b'ab')):
    show(lambda: sum([], start))
    show(lambda: sum([], start=start))
    show(lambda: sum(iter([]), start))
    show(lambda: sum((x for x in [1]), start))
    show(lambda: sum(bytearray(b'ab'), start))
    show(lambda: sum(It(), start))
    show(lambda: sum(Item(), start))
    show(lambda: sum(5, start))

show(lambda: sum([bytearray(b'a')], b''))
show(lambda: sum(bytearray(b'ab')))
show(lambda: sum(bytearray(b'ab'), 1))
show(lambda: sum([[1], [2]], []))
