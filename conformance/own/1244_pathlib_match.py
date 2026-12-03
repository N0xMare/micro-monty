# `PurePath.match` as CPython's: part by part from the right with the
# anchor as a part, `case_sensitive`, and `*` matching no separator.
from pathlib import Path, PurePath, PurePosixPath

for path, pattern, kw in [
    ('/', '/', {}),
    ('/', '*', {}),
    ('/', '/*', {}),
    ('/a', '/', {}),
    ('/a', '/a', {}),
    ('/a', '/*', {}),
    ('/a/b', '/*', {}),
    ('a', '/', {}),
    ('', '/', {}),
    ('//a', '//a', {}),
    ('//a', '/a', {}),
    ('A/B.PY', '*.py', {}),
    ('A/B.PY', '*.py', {'case_sensitive': False}),
    ('a/b.py', '*.PY', {'case_sensitive': False}),
    ('a/b.py', '*.PY', {'case_sensitive': True}),
    ('a/b.py', '*.PY', {'case_sensitive': None}),
    ('a/b.py', '*.PY', {'case_sensitive': 0}),
    ('a/b.py', 'A/*.PY', {'case_sensitive': False}),
    ('/A/b.py', '/a/*.py', {'case_sensitive': False}),
    ('a/b/c.py', 'a/**/c.py', {}),
    ('a/b/c.py', 'b/*.py', {}),
    ('a/b/c.py', 'a/*.py', {}),
    ('/a/b/c.py', '/a/*/c.py', {}),
    ('/a/b/c.py', '/b/c.py', {}),
    ('a/b', 'a/b/', {}),
    ('a/.b', '*', {}),
    ('a/b.py', '[a-c].py', {}),
    ('a/B.py', '[a-c].py', {'case_sensitive': False}),
    ('a/b.py', '?.py', {}),
    ('a/bc.py', '?.py', {}),
]:
    print(repr(path), repr(pattern), kw, PurePath(path).match(pattern, **kw))

print(Path('/').match('/'), PurePosixPath('/a').match(PurePath('/a')))
for path, pattern in [('', ''), ('a', ''), ('a', '.')]:
    try:
        PurePath(path).match(pattern)
    except ValueError as e:
        print(repr(path), repr(pattern), 'ValueError', e)
