# `struct.calcsize` and the item count a long format packs, past one
# step's scan (2^17 bytes): scanned a window a step, as `pack`'s format.
# Sizes, alignment, counts, whitespace, and the errors at the end.
import struct

formats = [
    'x' * 200_000, 'i' * 150_000, 'bi' * 70_000, '3h' * 70_000, '<' + 'i' * 150_000,
    '!' + 'q' * 140_000, ' ' * 200_000 + 'q', 'c' * 131_072, 'c' * 131_073,
    '0' * 200_000 + '5s', '9' * 30 + 's' + 'x' * 140_000,
    'x' * 200_000 + '!', 'x' * 200_000 + '12', 'x' * 140_000 + '9' * 30 + 'x',
    b'xi' * 70_000,
]
for f in formats:
    try:
        size = struct.calcsize(f)
    except struct.error as e:
        size = ('error', str(e))
    try:
        s = struct.Struct(f)
        st = (s.size, len(s.format))
    except struct.error as e:
        st = ('error', str(e))
    print(len(f), size, st)

f = 'b' * 140_000
print(len(struct.pack(f, *([1] * 140_000))))
try:
    struct.pack(f, 1, 2)
except struct.error as e:
    print(e)
print(len(struct.unpack(f, bytes(140_000))))
