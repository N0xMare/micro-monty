# Nonfinite conversion emits the same token up to the precision limit.
inf = float('inf')
limit = 2**31 - 1 - 1024
for precision in (6, limit):
    assert '%.*f' % (precision, inf) == 'inf'
try:
    '%.*f' % (limit + 1, inf)
except ValueError as e:
    assert str(e) == 'precision too big'
else:
    assert False
