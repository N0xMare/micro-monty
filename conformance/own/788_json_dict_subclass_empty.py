# `json.dumps` calls a dict subclass's `items()` even when the backing
# dict is empty, whatever its `__len__` or `__bool__` say.
import json


class D(dict):
    def items(self):
        return [('a', 1)]

    def __len__(self):
        return 0

    def __bool__(self):
        return False


class Z(dict):
    def items(self):
        return []


z = Z()
z.items = lambda: [('a', 1)]
for kw in ({}, {'indent': 1}, {'sort_keys': True}):
    assert json.dumps(D(q=1), **kw) == json.dumps({'a': 1}, **kw)
    assert json.dumps([D(q=2)], **kw) == json.dumps([{'a': 1}], **kw)
    assert json.dumps(D(), **kw) == json.dumps({'a': 1}, **kw)
    assert json.dumps(z, **kw) == json.dumps({'a': 1}, **kw)
    assert json.dumps(Z(q=1), **kw) == '{}'
