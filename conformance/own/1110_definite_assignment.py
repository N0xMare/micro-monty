"""A local read checks whether its assignment actually ran."""


def outcome(fn, arg):
    try:
        return fn(arg)
    except UnboundLocalError:
        return 'unbound'


def if_and(flag):
    if flag and (x := 11):
        pass
    return x


def if_or(flag):
    if flag or (x := 13):
        pass
    return x


def or_value(flag):
    result = flag or (x := 17)
    return x + 1


def compare(first):
    result = first < 3 < (x := 19)
    return x


def conditional(flag):
    result = (x := 23) if flag else 0
    return x


def sibling_arm(flag):
    return (x := 29) if flag else x


def if_else(flag):
    if flag:
        x = 31
    else:
        pass
    return x


def while_else(flag):
    while flag and (x := 37):
        break
    else:
        pass
    return x


def for_else(items):
    for x in items:
        break
    else:
        pass
    return x


def try_except_finally(raises):
    try:
        if raises:
            raise ValueError
    except (x := ValueError):
        pass
    finally:
        result = x.__name__
    return result


class Suppress:
    def __init__(self, items):
        self.items = items

    def __enter__(self):
        return self.items

    def __exit__(self, *exc):
        return True


def with_target(items):
    with Suppress(items) as ((a, b), x):
        pass
    return x


def match_case(subject):
    match subject:
        case [item] if (x := item) > 0:
            pass
    return x


def comprehension(items):
    result = [(x := item) for item in items if item > 0]
    return x


def assert_message(bind):
    assert True, (x := 61)
    if bind:
        x = 67
    return x


def deleted(drop):
    x = 43
    if drop:
        del x
    return x


for fn, bound, unbound, expected in (
    (if_and, True, False, 11),
    (if_or, False, True, 13),
    (or_value, False, True, 18),
    (compare, 2, 3, 19),
    (conditional, True, False, 23),
    (sibling_arm, True, False, 29),
    (if_else, True, False, 31),
    (while_else, True, False, 37),
    (for_else, [41], [], 41),
    (try_except_finally, True, False, 'ValueError'),
    (with_target, ((1, 2), 47), ((1,), 47), 47),
    (match_case, [53], [], 53),
    (comprehension, [-1, 59], [-1], 59),
    (assert_message, True, False, 67),
    (deleted, False, True, 43),
):
    assert outcome(fn, bound) == expected, fn.__name__
    assert outcome(fn, unbound) == 'unbound', fn.__name__
