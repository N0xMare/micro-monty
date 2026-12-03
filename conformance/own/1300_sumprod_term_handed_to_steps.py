# `math.sumprod` adds each product to its total. A `bytes` repeat long
# enough to be copied a step at a time hands its copy to `_steps`; the
# product is finished before the addition, so the TypeError names `bytes`
# and never the internal value that stands for the pending copy.
import math

for xs, ys in (([b'a'], [10_000_000]), ([10_000_000], [b'a']), ([b'a'], [3]),
               (['a'], [10_000_000]), ([1, b'ab'], [2, 6_000_000])):
    try:
        math.sumprod(xs, ys)
    except TypeError as e:
        print(type(e).__name__, e)

print(len(math.prod([b'a', 10_000_000])))
