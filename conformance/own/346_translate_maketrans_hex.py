# str.translate and str.maketrans; bytes.translate and bytes.fromhex, with
# CPython's errors (docs/spec.md §12). Builtin dict tables run natively;
# other mappings and values go through the prelude twin.
def show(f, *a, **k):
    try:
        print(repr(f(*a, **k)))
    except BaseException as e:
        print(type(e).__name__, e)
t = str.maketrans('abc', 'xyz', 'd')
print(sorted(t.items()))
show('abcdabcd'.translate, t)
show('héllo wörld ✓'.translate, {ord('é'): 'e', ord('ö'): None, ord('✓'): 0x2717, 32: '__'})
show('abc'.translate, {97: True, 98: 1.5})
show('abc'.translate, {97: -1})
show('abc'.translate, {97: 0x110000})
show('abc'.translate, 'XYZ' * 40)
show('abc'.translate, ['A'] * 98)
class M(dict):
    def __missing__(self, k): return chr(k).upper()
show('abc'.translate, M({98: 'B!'}))
class G:
    def __getitem__(self, k):
        if k == 99: raise LookupError
        return k + 1
show('abc'.translate, G())
show('abc'.translate, 5)
show(str.maketrans, {'a': 'b', 98: None})
show(str.maketrans, {'ab': 'b'})
show(str.maketrans, {1.5: 'b'})
show(str.maketrans, 'ab')
show(str.maketrans, 'ab', 'c')
show(str.maketrans, 'ab', 3)
show(str.maketrans, 3, 'ab')
show(str.maketrans, 'ab', 'cd', 5)
show(''.maketrans, 'a', 'b')
abc_xyz = bytes(bytearray(range(256)).translate(None))
tbl = bytearray(range(256))
for a, b in zip(b'abc', b'xyz'):
    tbl[a] = b
tbl = bytes(tbl)
show(b'abcabc'.translate, tbl)
show(b'abcabc'.translate, None, b'b')
show(b'abcabc'.translate, None, delete=b'ac')
show(b'abc'.translate, b'x')
show(b'abc'.translate, 'x' * 256)
show(b'abc'.translate, None, 'a')
print(b'xyz'.translate(None) is not None, 'translate' in dir(''))
class B(bytes): pass
print(type(B.fromhex('0aff')).__name__, B.fromhex('0aff'), type(B(b'x').fromhex('00')).__name__)
class S(str): pass
print(S.maketrans('a', 'b'), S('abc').translate({97: 'q'}), type(S('abc').translate({})).__name__)
ba = bytearray(b'a\tbc\tabc')
for r in (ba.translate(tbl), ba.translate(None, b'b'), ba.translate(None),
          bytearray.fromhex('41 42'), ba.fromhex('43')):
    print(type(r).__name__, r)
print(ba.translate(None) is ba, b'ab'.translate(bytearray(range(256))), b'ab'.translate(None, bytearray(b'a')))
