# An operand already evaluated keeps its value when a walrus evaluated
# after it, before the operation, rebinds the same local: in a binary
# operand, a call, a comparison, a subscript or a comprehension, in a
# lambda's defaults (evaluated where the lambda is; its body is not), and
# in the receiver of an assignment, augmented assignment or `del`.


class Box:
    def __init__(self, name, a):
        self.name = name
        self.a = a

    def __repr__(self):
        return f"{self.name}({self.a})"


class Grid:
    def __getitem__(self, k):
        return ("get", k)


def operands():
    x = 1
    print(x + (x := 10), x)
    x = 2
    print(x * 3 - (x := 100), x)
    x = 5
    print(x - (lambda: (x := 1000))(), x)
    x = [1]
    print(x + [(x := [7]), x], x)


def calls():
    def f(*a):
        return a

    x = 1
    print(f(x, (x := 2), x), x)
    x = old = [0]
    x.append((x := ["new"]))
    print(old, x)
    x = "ab"
    print(x.replace("a", (x := "z")), x)


def comparisons():
    x = 1
    print(x < (x := 0), x)
    x = 1
    print(x < (x := 5) <= x, x)
    x = 2
    print(x in (x := [1, 2]), x)
    x = 2
    print(x == 2 != (x := 9), x)


def subscripts():
    x, y = [1, 2, 3], [10, 20, 30]
    print(x[(x := y) and 1], x)
    x = [1, 2, 3]
    print(x[(x := y) and 1 :], x)
    g = Grid()
    print(g[(g := 0) or 1 :, ::2], g)
    x = {"k": "old"}
    print(x[next(iter((x := {"k": "new"})))], x)


def comprehensions():
    x = 1
    print(x + sum([(x := v) for v in range(4)]), x)
    x = 1
    print(x + len([v for v in range(3)]), x)
    x = [1, 2]
    print(x[[(x := [9, 9]) for _ in "a"][0] and 0], x)
    x = 4
    print(x * next((x := v) for v in (3,)), x)
    x = 2
    print(x - sum({(x := v): v for v in (6, 7)}), x)


def lambda_defaults():
    x = 1
    print(x + (lambda a=(x := 100): a)(), x)
    x = 2
    print(x * (lambda *, k=(x := 7): k)(), x)
    x = 3
    print(x - (lambda a=(lambda b=(x := 30): b)(): a)(), x)
    x = 4
    print(x + (lambda a=1, b=(x := 40), *c, d=(x := 400): a + b + d)(), x)
    x = [1, 2]
    print(x[(lambda a=(x := [5, 6]): 1)()], x)
    x = 1
    fs = [lambda a=(x := v): a for v in range(3)]
    print([h() for h in fs], x)


def targets():
    o = b = Box("o", 1)
    p = Box("p", 10)
    o.a += (o := p).a
    print(b, o)
    o = b = Box("o", 1)
    o.a = (o := p).a + 1
    print(b, o)
    x = a = [1, 2]
    y = [10, 20]
    x[(x := y) and 0] += 5
    print(a, y)
    x = a = [1, 2]
    x[0] += (x := y)[1]
    print(a, y)
    x = a = [1, 2]
    x[(x := y) and 1] = 99
    print(a, y)
    x = a = [1, 2, 3]
    y = [10, 20, 30]
    x[(x := y) and 1 :] = [0]
    print(a, y)
    x = a = [1, 2]
    y = [10, 20]
    del x[(x := y) and 0]
    print(a, y)
    x = a = [1, 2, 3]
    y = [10, 20, 30]
    del x[: len((x := y)) - 2]
    print(a, y)
    x = a = [1, 2]
    y = [10, 20]
    x[(lambda a=(x := y): 0)()] = 7
    print(a, y)


def in_a_loop():
    out = []
    x = 0
    for i in range(3):
        out.append(x + (x := i * 10))
    print(out, x)


operands()
calls()
comparisons()
subscripts()
comprehensions()
lambda_defaults()
targets()
in_a_loop()
x = 1
print(x + (x := 2), x)
