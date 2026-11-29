# A keyword cannot fill the positional-only iterable slot.
try:
    sum(iterable=[1])
except TypeError as e:
    assert str(e) == 'sum() takes at least 1 positional argument (0 given)', str(e)
else:
    assert False, 'expected TypeError'

assert sum([2, 3], start=7) == 12
