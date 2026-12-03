# `fromisoformat` with long fractions, zones and edges: the zone sign and
# the fraction's digits are found by scans of the text; results and
# errors as CPython's.
import datetime

D, T = datetime.datetime, datetime.time
cases = [
    '2020-01-01T00:00:00.' + '1' * 200_000, '2020-01-01T00:00:00.' + '9' * 200_000 + '+05:30',
    '2020-01-01T00:00:00.' + '1' * 200_000 + 'Z', '2020-01-01T00:00:00.' + '1' * 200_000 + 'x',
    '2020-01-01T00:00:00,123456789-01:00', '2020-01-01T00:00:00.' + '1' * 100 + '+', '2020-01-01T',
    '2020-01-01T1', '2020-01-01T12', '2020-01-01T12:3', '2020-01-01T12:30Z', '2020-01-01T12:30:00.',
    '2020-01-01T12:30:00.5+01:00:00.5', '2020-01-01T24:00', '2020-01-01 10:00:00+0500',
]
for s in cases:
    try:
        r = D.fromisoformat(s)
    except ValueError as e:
        r = ('ValueError', str(e)[:60])
    print(len(s), r)
for s in ['12:00:00.' + '7' * 150_000, '12:00:00.' + '7' * 150_000 + '-02:00', 'T12', '12:00Z', '']:
    try:
        r = T.fromisoformat(s)
    except ValueError as e:
        r = ('ValueError', str(e)[:60])
    print(len(s), r)
