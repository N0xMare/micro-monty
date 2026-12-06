# Conformance results: micro-monty

[M] `cargo xtask conformance --engine micro-monty` over the 726 cases of `conformance/monty/` (Monty `66fff6bf`). Each case runs through `mm exec --json` (release build) under `conformance/oracle.py` on CPython 3.14.7, which checks the case's expectation the way Monty's datatest checks its Monty side (see `conformance/README.md`). Per-case results are in `micro-monty.jsonl`; `cargo xtask check` reruns the corpus with `--check` and fails on any change: a newly failing case is a regression, and a newly passing one has to be recorded by regenerating both files with `cargo xtask conformance --engine micro-monty`.

Tags are those of `summary.md`. `call-external` cases use mm's CLI fixture emulation (see `conformance/README.md`). Skipped: `mount-fs` cases (they need the host filesystem), `excluded` cases (`refcount__*`) and ref-counts expectations. `crash` is a panic, signal or missing report from `mm`; `timeout` is a case that used more than 10 s of mm's CPU time (or ran past 60 s).

| Tag | Cases | Pass | Fail | Skip | Crash | Timeout | Error |
|---|---:|---:|---:|---:|---:|---:|---:|
| `cpython` | 568 | 510 | 58 | 0 | 0 | 0 | 0 |
| `host` | 81 | 66 | 3 | 12 | 0 | 0 | 0 |
| `monty-specific` | 8 | 2 | 6 | 0 | 0 | 0 | 0 |
| `excluded` | 69 | 0 | 0 | 69 | 0 | 0 | 0 |
| total | 726 | 578 | 67 | 81 | 0 | 0 | 0 |

## Failures by first cause (67)

The first thing that stops each case: a feature `mm` reports it does not support, a 64-bit int limit (`bigint`), one int operation's work past about 50 ms (`int work cap`, docs/spec.md §11), a builtin it lacks, else how the result differs (`wrong output`, `wrong exception`, `wrong traceback`, `no exception raised`, `unexpected <Type>`), or `crash`/`timeout`. Largest first, to order the milestones.

| Cause | Cases | Examples |
|---|---:|---|
| does not support match statements | 18 | `match__all.py`, `match__async.py`, `match__body_traceback.py` |
| does not support complex numbers | 12 | `class__numeric.py`, `class__operators.py`, `complex__all.py` |
| unexpected AssertionError | 12 | `collections__deque.py`, `collections__namedtuple.py`, `id__non_overlapping_lifetimes_distinct_types.py` |
| missing builtin | 9 | `builtin__eval_exec.py`, `builtin__exec_import_traceback.py`, `builtin__exec_namespaces.py` |
| unexpected AttributeError | 5 | `args__macro_errors.py`, `bytes__methods.py`, `math__aggregates.py` |
| wrong traceback | 4 | `math__acosh_domain_error.py`, `math__atanh_domain_error.py`, `math__gamma_neg_int_error.py` |
| unexpected TypeError | 2 | `bool__arithmetic.py`, `bytes__percent_format.py` |
| wrong exception | 2 | `fstring__error_invalid_spec.py`, `fstring__error_invalid_spec_str.py` |
| int work cap | 1 | `builtin__math_funcs.py` |
| no exception raised | 1 | `import__star_error.py` |
| unexpected LookupError | 1 | `codecs__all.py` |

## Failing cases (67)

| Case | Tag | Status | Cause | Reason |
|---|---|---|---|---|
| `match__all.py` | cpython | fail | does not support match statements | unexpected exception: SyntaxError: micro-monty does not support match statements |
| `match__async.py` | cpython | fail | does not support match statements | unexpected exception: SyntaxError: micro-monty does not support match statements |
| `match__body_traceback.py` | cpython | fail | does not support match statements | traceback line 2: expected …e "match__body_traceback.py", line 11, in &lt;module>, got …e "match__body_traceback.py", line 2 |
| `match__class_error_traceback.py` | cpython | fail | does not support match statements | traceback line 2: expected …__class_error_traceback.py", line 17, in &lt;module>, got …__class_error_traceback.py", line 11 |
| `match__error_as_duplicate.py` | cpython | fail | does not support match statements | traceback line 2: expected …atch__error_as_duplicate.py", line 2, got …atch__error_as_duplicate.py", line 1 |
| `match__error_capture_unreachable.py` | cpython | fail | does not support match statements | traceback line 2: expected …rror_capture_unreachable.py", line 2, got …rror_capture_unreachable.py", line 1 |
| `match__error_different_names.py` | cpython | fail | does not support match statements | traceback line 2: expected …h__error_different_names.py", line 2, got …h__error_different_names.py", line 1 |
| `match__error_duplicate_bigint_key.py` | cpython | fail | does not support match statements | traceback line 2: expected …ror_duplicate_bigint_key.py", line 2, got …ror_duplicate_bigint_key.py", line 1 |
| `match__error_duplicate_binary_complex_key.py` | cpython | fail | does not support match statements | traceback line 2: expected …icate_binary_complex_key.py", line 2, got …icate_binary_complex_key.py", line 1 |
| `match__error_duplicate_complex_key.py` | cpython | fail | does not support match statements | traceback line 2: expected …or_duplicate_complex_key.py", line 2, got …or_duplicate_complex_key.py", line 1 |
| `match__error_duplicate_int_key.py` | cpython | fail | does not support match statements | traceback line 2: expected …_error_duplicate_int_key.py", line 2, got …_error_duplicate_int_key.py", line 1 |
| `match__error_duplicate_key.py` | cpython | fail | does not support match statements | traceback line 2: expected …tch__error_duplicate_key.py", line 2, got …tch__error_duplicate_key.py", line 1 |
| `match__error_duplicate_name.py` | cpython | fail | does not support match statements | traceback line 2: expected …ch__error_duplicate_name.py", line 2, got …ch__error_duplicate_name.py", line 1 |
| `match__error_duplicate_zero_key.py` | cpython | fail | does not support match statements | traceback line 2: expected …error_duplicate_zero_key.py", line 2, got …error_duplicate_zero_key.py", line 1 |
| `match__error_multiple_stars.py` | cpython | fail | does not support match statements | traceback line 2: expected …ch__error_multiple_stars.py", line 2, got …ch__error_multiple_stars.py", line 1 |
| `match__error_or_wildcard_unreachable.py` | cpython | fail | does not support match statements | traceback line 2: expected …_or_wildcard_unreachable.py", line 2, got …_or_wildcard_unreachable.py", line 1 |
| `match__error_repeated_attr.py` | cpython | fail | does not support match statements | traceback line 2: expected …tch__error_repeated_attr.py", line 6, got …tch__error_repeated_attr.py", line 5 |
| `match__error_wildcard_unreachable.py` | cpython | fail | does not support match statements | traceback line 2: expected …ror_wildcard_unreachable.py", line 2, got …ror_wildcard_unreachable.py", line 1 |
| `class__numeric.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `class__operators.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `complex__all.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `complex__error_ordering.py` | cpython | fail | does not support complex numbers | traceback line 2: expected …complex__error_ordering.py", line 5, in &lt;module>, got …complex__error_ordering.py", line 5 |
| `complex__error_zero_power.py` | cpython | fail | does not support complex numbers | traceback line 2: expected …mplex__error_zero_power.py", line 5, in &lt;module>, got …mplex__error_zero_power.py", line 5 |
| `complex__format.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `csv__writer.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `decimal__context.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `decimal__methods.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `fstring__all.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `int__bigint.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `sequence__repeat.py` | cpython | fail | does not support complex numbers | unexpected exception: SyntaxError: micro-monty does not support complex numbers |
| `collections__deque.py` | cpython | fail | unexpected AssertionError | unexpected exception: AssertionError: a NaN element makes the ordering false |
| `collections__namedtuple.py` | cpython | fail | unexpected AssertionError | unexpected exception: AssertionError: a NaN element leaves the pair unordered |
| `id__non_overlapping_lifetimes_distinct_types.py` | monty-specific | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `id__non_overlapping_lifetimes_same_types.py` | cpython | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `import__sys_monty.py` | monty-specific | fail | unexpected AssertionError | unexpected exception: AssertionError: version should be 3.14.0 (Monty), got '&lt;version> (micro-monty)' |
| `iter__generator_expr_type.py` | monty-specific | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `str__format.py` | cpython | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `str__percent_format.py` | cpython | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `typing__get_type_hints.py` | cpython | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `typing__get_type_hints_dataclasses.py` | cpython | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `typing__get_type_hints_external.py` | host | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `typing__get_type_hints_external_async.py` | host | fail | unexpected AssertionError | unexpected exception: AssertionError |
| `builtin__eval_exec.py` | cpython | fail | missing builtin | unexpected exception: NameError: name 'eval' is not defined. micro-monty does not support eval() |
| `builtin__exec_import_traceback.py` | cpython | fail | missing builtin | traceback line 7: expected \~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~, got \~\~\~\~ |
| `builtin__exec_namespaces.py` | cpython | fail | missing builtin | unexpected exception: NameError: name 'exec' is not defined. micro-monty does not support exec() |
| `builtin__exec_traceback.py` | cpython | fail | missing builtin | traceback line 4: expected \~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~\~, got \~\~\~\~ |
| `ext_call__eval_exec.py` | host | fail | missing builtin | unexpected exception: NameError: name 'eval' is not defined. micro-monty does not support eval() |
| `functools__lru_cache.py` | cpython | fail | missing builtin | unexpected exception: NameError: name 'eval' is not defined. micro-monty does not support eval() |
| `inline__string_operations.py` | cpython | fail | missing builtin | unexpected exception: NameError: name 'eval' is not defined. micro-monty does not support eval() |
| `typing__get_type_hints_classes.py` | cpython | fail | missing builtin | unexpected exception: NameError: name 'complex' is not defined |
| `typing__get_type_hints_functions.py` | cpython | fail | missing builtin | unexpected exception: NameError: name 'complex' is not defined |
| `args__macro_errors.py` | cpython | fail | unexpected AttributeError | unexpected exception: AttributeError: module 'math' has no attribute 'dist' |
| `bytes__methods.py` | cpython | fail | unexpected AttributeError | unexpected exception: AttributeError: 'bytes' object has no attribute 'capitalize' |
| `math__aggregates.py` | cpython | fail | unexpected AttributeError | unexpected exception: AttributeError: module 'math' has no attribute 'dist' |
| `math__module.py` | cpython | fail | unexpected AttributeError | unexpected exception: AttributeError: module 'math' has no attribute 'cbrt' |
| `str__methods.py` | cpython | fail | unexpected AttributeError | unexpected exception: AttributeError: 'str' object has no attribute 'swapcase' |
| `math__acosh_domain_error.py` | cpython | fail | wrong traceback | traceback line 4: expected \~\~\~\~\~\~\~\~\~\~\~\~\~\~\~, got \~\~\~\~\~\~\~\~\~\~ |
| `math__atanh_domain_error.py` | cpython | fail | wrong traceback | traceback line 4: expected \~\~\~\~\~\~\~\~\~\~\~\~\~, got \~\~\~\~\~\~\~\~\~\~ |
| `math__gamma_neg_int_error.py` | cpython | fail | wrong traceback | traceback line 4: expected \~\~\~\~\~\~\~\~\~\~\~\~\~, got \~\~\~\~\~\~\~\~\~\~ |
| `math__log1p_domain_error.py` | cpython | fail | wrong traceback | traceback line 4: expected \~\~\~\~\~\~\~\~\~\~\~\~\~\~, got \~\~\~\~\~\~\~\~\~\~ |
| `bool__arithmetic.py` | cpython | fail | unexpected TypeError | unexpected exception: TypeError: unsupported operand type(s) for %: 'bytes' and 'bool' |
| `bytes__percent_format.py` | cpython | fail | unexpected TypeError | unexpected exception: TypeError: unsupported operand type(s) for %: 'bytes' and 'bytes' |
| `fstring__error_invalid_spec.py` | monty-specific | fail | wrong exception | expected SyntaxError("Invalid format specifier '10xyz'"), got ValueError("Invalid format specifier '10xyz' for object of type 'int'… |
| `fstring__error_invalid_spec_str.py` | monty-specific | fail | wrong exception | expected SyntaxError("Invalid format specifier 'abc'"), got ValueError("Invalid format specifier 'abc' for object of type 'str'") |
| `builtin__math_funcs.py` | cpython | fail | int work cap | unexpected exception: MemoryError: integer operation too large |
| `import__star_error.py` | monty-specific | fail | no exception raised | no exception raised, expected Traceback (most recent call last):\\n  File "import__star_error.py", line 4, in &lt;module>\\n    from s… |
| `codecs__all.py` | cpython | fail | unexpected LookupError | unexpected exception: LookupError: unknown encoding: utf-32 |
