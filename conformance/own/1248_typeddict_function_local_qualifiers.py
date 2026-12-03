# A class-syntax TypedDict defined in a function reads its annotations'
# names from the function's scope (and the functions around it, past
# enclosing class bodies) before the module's, as CPython's __annotate__
# closes over them: a local that shadows a qualifier is not one.
from typing import Annotated, NotRequired, Required, TypedDict
import typing


def shadowed():
    NotRequired = int

    class TD(TypedDict):
        a: int
        b: NotRequired

    return sorted(TD.__required_keys__), sorted(TD.__optional_keys__)


def shadowed_in_outer():
    Required = str

    def inner():
        class TD(TypedDict, total=False):
            a: Required
            b: int

        return TD

    TD = inner()
    return sorted(TD.__required_keys__), sorted(TD.__optional_keys__), list(TD.__annotations__)


def nested_class():
    NotRequired = bytes

    class Outer:
        class TD(TypedDict):
            a: NotRequired
            b: Annotated[int, 'meta']

    return sorted(Outer.TD.__required_keys__), sorted(Outer.TD.__optional_keys__)


def local_module():
    typing = None

    class TD(TypedDict):
        a: typing.NotRequired[int]

    return sorted(TD.__required_keys__)


def bound_later():
    class C:
        x: Late

    Late = int
    return list(C.__annotations__), Late


def local_class_scope():
    class TD(TypedDict):
        Required = int
        a: Required
        b: str

    return sorted(TD.__required_keys__), 'Required' in TD.__dict__


print(shadowed())
print(shadowed_in_outer())
print(nested_class())
print(local_module())
print(bound_later())
print(local_class_scope())
