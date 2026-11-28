# CPython-side mutable fixture semantics, without imposing those semantics
# on micro-monty's immutable host record classes.
from dataclasses import dataclass

@dataclass
class Point:
    x: int
    y: int
    dimensions = 2

    def sum(self):
        return self.x + self.y

    def add(self, dx, dy):
        return Point(self.x + dx, self.y + dy)

    def scale(self, factor):
        return Point(self.x * factor, self.y * factor)

    def describe(self, label='point'):
        return f'{label}({self.x}, {self.y})'

@dataclass
class MutablePoint:
    x: int
    y: int
    dimensions = 2

    def sum(self):
        return self.x + self.y

    def shift(self, dx, dy):
        self.x += dx
        self.y += dy

    @property
    def boom(self):
        raise KeyError('boom')

@dataclass
class User:
    name: str
    active: bool = True

    def greeting(self):
        return f'Hello, {self.name}!'

@dataclass
class Empty:
    pass

def make_point():
    return Point(1, 2)

def make_mutable_point():
    return MutablePoint(1, 2)

def make_user(name):
    return User(name)

def make_empty():
    return Empty()
