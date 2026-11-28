# A nonfinite conversion emits the same token regardless of precision.
inf = float('inf')
for precision in (6, 2_147_482_624):
    assert '%.*f' % (precision, inf) == 'inf'
    assert b'%.*f' % (precision, inf) == b'inf'
