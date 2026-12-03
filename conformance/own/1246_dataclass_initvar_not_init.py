# An InitVar with `init=False` is no `__init__` parameter: CPython's
# generated `__init__` passes it to `__post_init__` by its name, a global
# of the defining module, so an unbound one raises NameError when the
# class is called, not when it is made.
from dataclasses import InitVar, dataclass, field, fields


def show(f):
    try:
        print(repr(f()))
    except Exception as e:
        print(type(e).__name__, e, getattr(e, 'name', None))


@dataclass
class A:
    a: int
    x: InitVar[str] = field(init=False)
    y: InitVar[int] = 4

    def __post_init__(self, x, y):
        self.got = (x, y)


print([f.name for f in fields(A)])
show(lambda: A(1).got)
x = 'module x'
show(lambda: A(1).got)
x = 'rebound'
show(lambda: A(1, 5).got)
del x
show(lambda: A(1).got)


def local():
    @dataclass
    class B:
        z: InitVar[int] = field(init=False, default=0)

        def __post_init__(self, z):
            self.z = z

    return B


B = local()
show(lambda: B().z)
z = 9
show(lambda: B().z)


@dataclass
class NoPost:
    q: InitVar[int] = field(init=False, default=3)


show(lambda: NoPost())


def factory():
    @dataclass
    class F:
        w: InitVar[list] = field(init=False, default_factory=list)

    return F


show(factory)
