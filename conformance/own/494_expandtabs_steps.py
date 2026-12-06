# A wide tab is written a step at a time (docs/spec.md §5): a short str
# whose tabs widen it past a step goes the stepped way a long str does.
# Results must match CPython.


def sig(t):
    return len(t), t[:12], t[-12:], t.count(' ')


for size in [3_000_000, 1_048_576, 1_048_577, 2_097_153]:
    print(size, sig('\t'.expandtabs(size)))
    print(sig('ab\tc\xe9\t\n\tz'.expandtabs(size)))
print(sig(('x' + '\t' * 9).expandtabs(300_000)))
print(sig(('\t' * 600).expandtabs(1_000)), sig(('\u20ac\t' * 70_000).expandtabs(9)))
print(repr('a\tb'.expandtabs(0)), repr('\t\t'.expandtabs(3)))
