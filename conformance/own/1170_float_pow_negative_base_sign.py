# The sign of a negative float base raised to an integral float exponent:
# odd exponents keep it, even ones drop it, on both sides of 2^32 (where
# square-and-multiply gives way to exp(y log |x|)) and of 2^53 (where every
# float is even), for **, pow and math.pow. Magnitudes are compared with
# the positive base's, not printed, so the last bit of the host's libm
# does not matter.
import math

two32 = 2.0**32
two53 = 2.0**53
bases = (-1.0, -(1 + 2.0**-52), -(1 - 2.0**-53), -(1 - 2.0**-30))
exps = (
    3.0, -3.0, 4.0, -4.0,
    two32 - 1, two32, two32 + 1, -(two32 + 1), -(two32 + 2),
    two53 - 1, -(two53 - 1), two53 - 2, two53, two53 + 2, -(two53 + 2),
    2.0**52 + 1, 2.0**60, 1e300,
)
for x in bases:
    row = []
    for y in exps:
        for f in (lambda: x**y, lambda: pow(x, y), lambda: math.pow(x, y)):
            try:
                r = f()
                row.append((math.copysign(1.0, r), r if r in (0.0, 1.0, -1.0) else abs(r) == (-x) ** y))
            except Exception as e:
                row.append(type(e).__name__)
    print(row)
# int exponents past 2^53 round to an even float first.
print((-1.0) ** (2**53 + 1), (-1.0) ** (2**53 + 3), (-1.0) ** (2**53 - 1), (-1.0) ** -(2**53 + 1))
