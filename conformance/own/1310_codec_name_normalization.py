# A codec name is normalized as `encodings.normalize_encoding` does: an
# alphanumeric or `.` after punctuation writes `_` once something is
# written, a non-ASCII alphanumeric writes nothing more, and the rest is
# passed over. A name under 64 KiB natively, one of 64 KiB or more by the
# prelude a char at a time: the names below, then padded past 64 KiB
# before and after, with punctuation, spaces, non-ASCII letters before the
# first written char and non-ASCII punctuation after the last. (A
# non-ASCII letter after punctuation inside a name, `utf-é-8`, and a
# non-ASCII digit, `cp٣65001`, are left out: CPython's lookup takes the
# first and refuses the second, where `normalize_encoding` gives
# `utf__8` and `cp65001`.)
pad = '-' * 61
names = [
    'utf-8', 'UTF--8', 'utf_8', 'utf.8', '..utf.8', 'u.t.f.8', 'utf 8', 'utf8é',
    'é-utf8', 'utfé8', 'utf–8', 'latin–1', 'Ü', 'ascii' + '-' * 200,
    '-' * 200 + 'ascii', pad + 'utf8', pad + 'u-tf8', 'utf' + pad + '8',
    'utf' + 'é' * 70 + '8', 'utf-' + 'é' * 70 + '8', 'é' * 100 + 'latin1',
    'latin' + '\u2007' * 3 + '1',
    '', '-', '.', 'x' * 30, 'utf_8_sig', 'utf-16-le', 'UTF-32BE', 'us-ascii',
]


def show(n):
    try:
        b = 'aé'.encode(n, 'replace')
    except LookupError as e:
        b = ('LookupError', len(str(e)), str(e)[:20])
    try:
        d = b'abcd'.decode(n, 'replace')
    except LookupError as e:
        d = ('LookupError', len(str(e)), str(e)[:20])
    print(repr(n[:12]), len(n), b, d)


for n in names:
    show(n)
for n in ['utf-8', 'UTF--8', 'latin_1', 'u.t.f.8', 'utf8é', 'x' * 30, '']:
    for long in ['-' * 70_000 + n, n + ' ' * 70_000, 'é' * 40_000 + n, n + '€' * 30_000]:
        show(long)
long = '-' * 70_000 + 'utf-16-le'
print(bytes('aé', long), bytearray('aé', long), str(b'a\x00', long))
try:
    'aé'.encode('-' * 70_000 + 'ascii', 'bogus')
except LookupError as e:
    print('LookupError', e)
