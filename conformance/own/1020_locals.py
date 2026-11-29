from functools import cache

module_scope = locals()
late_global = 'module'
assert module_scope['late_global'] == late_global
assert vars()['module_scope'] is module_scope


class CallerLocals:
    class_scope = vars()
    late_class = 'class'
    assert class_scope['late_class'] == late_class
    __next__ = locals


def through_wrappers():
    marker = 42
    cached = cache(cache(locals))
    assert next(CallerLocals(), None) == {'marker': marker, 'cached': cached}
    assert cached() == {'marker': marker, 'cached': cached}


def outer(free):
    def inner(arg):
        assert free == 'outer'
        cell = 'cell'

        def capture():
            return cell

        unbound: int
        deleted = True
        del deleted
        snap = vars()
        assert snap == {'arg': 7, 'cell': 'cell', 'capture': capture, 'free': 'outer'}
        cell = 'later'
        snap['arg'] = -1
        assert arg == 7 and snap['cell'] == 'cell' and capture() == 'later'
        assert [locals()['arg'] for arg in [11]] == [11]
        assert locals()['arg'] == 7

    inner(7)


through_wrappers()
outer('outer')
assert [locals() for key in ['comp']] == [{'key': 'comp'}]
assert 'late_global' not in CallerLocals.class_scope

# Namespace writes are deliberately refused by micro-monty. CPython uses
# real dictionaries and accepts these writes in the isolated test module.
for view in (module_scope, CallerLocals.class_scope):
    if isinstance(view, dict):
        view['new_key'] = True
    else:
        try:
            view['new_key'] = True
        except TypeError:
            pass
        else:
            raise AssertionError('namespace view accepted a write')
