//! Snapshot consistency tests for cold native chunked operations (`datetime`
//! `strptime` and `struct` pack/unpack jobs).

#![allow(
    clippy::cast_possible_truncation,
    clippy::expect_used,
    clippy::panic,
    reason = "tests"
)]

#[cfg(any(feature = "datetime", feature = "struct"))]
mod native_snapshots {
    use mm_core::{Reader, Ref, Value};
    use mm_engine::types::ty;
    use mm_engine::{Exit, SnapError, StdModule, Vm, VmConfig};

    fn objects(vm: &Vm, kind: u16) -> Vec<Ref> {
        let mut out = Vec::new();
        vm.heap.for_each_object(&mut |r, h| {
            if h.type_id() == kind {
                out.push(r);
            }
        });
        out
    }

    fn raw(vm: &Vm, r: Ref, i: u32) -> u64 {
        vm.heap.get_raw(r, i).expect("raw word")
    }

    #[cfg(feature = "datetime")]
    fn step_state(vm: &Vm, op: u8) -> Option<Ref> {
        objects(vm, ty::NSTATE).into_iter().find(|&r| {
            let n = vm.heap.header(r).expect("header").nvals();
            raw(vm, r, n) == u64::from(op)
        })
    }

    #[cfg(feature = "struct")]
    fn job_state(vm: &Vm, kind: u8) -> Option<(Ref, u32)> {
        objects(vm, ty::NSTATE).into_iter().find_map(|r| {
            let n = vm.heap.header(r).expect("header").nvals();
            (raw(vm, r, n) == u64::from(mm_engine::nstep::op::BYTES)
                && raw(vm, r, n + 1) == u64::from(kind))
            .then_some((r, n))
        })
    }

    fn session_with(
        src: &str,
        slice: u64,
        stop: impl Fn(&Vm) -> bool,
        stdlib: &'static [StdModule],
    ) -> Vm {
        let module = mm_parse::parse(src).expect("parses");
        let prog = mm_compile::compile(
            &module,
            mm_compile::Options {
                last_expr_value: false,
            },
        )
        .expect("compiles");
        let mut vm = Vm::new(VmConfig {
            stdlib,
            natives: &mm_natives::BUNDLE,
            ..VmConfig::default()
        })
        .expect("vm");
        let entry = vm.load(&prog, "crafted.py", src).expect("loads");
        vm.set_fuel(Some(slice));
        let mut exit = vm.run(entry);
        loop {
            match exit {
                Exit::Parked(_) if stop(&vm) => return vm,
                Exit::Parked(_) => {
                    vm.set_fuel(Some(slice));
                    exit = vm.resume();
                }
                Exit::Complete(_) => return vm,
                other => panic!(
                    "{src:?}: {other:?} {:?}",
                    vm.exception_parts(vm.exception())
                ),
            }
        }
    }

    fn restore_with(vm: &mut Vm, stdlib: &'static [StdModule]) -> Result<Vm, SnapError> {
        let mut image = Vec::new();
        vm.write_snapshot(&mut image).expect("at a safepoint");
        Vm::read_snapshot(
            &mut Reader::new(&image),
            stdlib,
            &mm_natives::BUNDLE,
            None,
            &mut |_, _, _, _| None,
            1 << 40,
        )
    }

    #[cfg(feature = "datetime")]
    #[test]
    fn strptime_restores_both_scans_and_refuses_a_forged_index() {
        use mm_engine::nstep::op::STRPTIME;
        let src =
            "def strptime(s, f):\n    from _mm import dt_strptime\n    return dt_strptime(s, f)\n";
        let program = mm_compile::compile_bundled(
            &mm_parse::parse(src).expect("parses"),
            mm_compile::Options::default(),
            mm_compile::bundled::Natives {
                datetime: true,
                asyncio: false,
            },
        )
        .expect("compiles");
        let stdlib: &'static [StdModule] = Box::leak(Box::new([StdModule {
            name: "bundled",
            code: Box::leak(mm_compile::pack::pack(&program.encode()).into_boxed_slice()),
            packing: None,
        }]));
        let src = "from bundled import strptime\n\
                   pad = ' \\t\\v\\x1c' * 70_000\n\
                   assert strptime(pad + '2024', pad + '%Y')[0][0] == 2024\n";
        // Restore at every park where STRPTIME is active.
        let module = mm_parse::parse(src).expect("parses");
        let prog = mm_compile::compile(
            &module,
            mm_compile::Options {
                last_expr_value: false,
            },
        )
        .expect("compiles");
        let mut vm = Vm::new(VmConfig {
            stdlib,
            natives: &mm_natives::BUNDLE,
            ..VmConfig::default()
        })
        .expect("vm");
        let entry = vm.load(&prog, "crafted.py", src).expect("loads");
        vm.set_fuel(Some(1));
        let mut exit = vm.run(entry);
        let mut parks = 0;
        loop {
            match exit {
                Exit::Parked(_) => {
                    if step_state(&vm, STRPTIME).is_some() {
                        parks += 1;
                        vm = restore_with(&mut vm, stdlib).expect("strptime restores");
                    }
                    vm.set_fuel(Some(1));
                    exit = vm.resume();
                }
                Exit::Complete(_) => break,
                other => panic!("{other:?}"),
            }
        }
        assert!(parks >= 4, "index scans parked {parks} times");

        let parked = |vm: &Vm| step_state(vm, STRPTIME).is_some();
        let mut vm = session_with(src, 1, parked, stdlib);
        assert!(restore_with(&mut vm, stdlib).is_ok());
        let r = step_state(&vm, STRPTIME).expect("state");
        let n = vm.heap.header(r).expect("header").nvals();
        vm.heap.set_raw(r, n + 1, u64::MAX).expect("word");
        assert_eq!(
            restore_with(&mut vm, stdlib).err(),
            Some(SnapError::Corrupt("native step"))
        );

        let alias = "from bundled import strptime\n\
                     assert strptime(' ' * 280_000 + '2024', ' ' * 8750 + '%Y')[0][0] == 2024\n";
        let mut vm = session_with(alias, 1, parked, stdlib);
        assert!(restore_with(&mut vm, stdlib).is_ok());
        let r = step_state(&vm, STRPTIME).expect("state");
        let fmt = vm
            .data_block(vm.heap.get(r, 1).expect("format"))
            .expect("block");
        let index = vm
            .heap
            .get(r, 2)
            .expect("index")
            .as_byte_ref()
            .expect("block");
        assert_eq!(
            vm.heap.bytes(fmt).expect("bytes").len(),
            vm.heap.bytes(index).expect("bytes").len()
        );
        vm.heap.set(r, 2, Value::from_byte_ref(fmt)).expect("index");
        assert_eq!(
            restore_with(&mut vm, stdlib).err(),
            Some(SnapError::Corrupt("references"))
        );
    }

    #[cfg(feature = "struct")]
    #[test]
    fn a_forged_struct_scalar_job_is_refused() {
        use mm_engine::bytes::{JOB_WORDS, W_CH, W_END, W_I, W_I0, W_O, W_PASS, W_RES, job};
        use mm_natives::structmod::{AT, BASE, CODE, COUNT, LEN, MODE, REPEAT, SINGLE, SIZE};
        let program = mm_compile::compile(
            &mm_parse::parse("pass\n").expect("parses"),
            mm_compile::Options::default(),
        )
        .expect("compiles");
        let stdlib: &'static [StdModule] = Box::leak(Box::new([StdModule {
            name: "struct",
            code: Box::leak(mm_compile::pack::pack(&program.encode()).into_boxed_slice()),
            packing: None,
        }]));
        let scan = "import struct\nv = struct._pack(b'<' + b'0' * 131072 + b'2I', (2, 3))\nassert v == b'\\x02\\x00\\x00\\x00\\x03\\x00\\x00\\x00'\n";
        let emit = "import struct\nv = struct._unpack('<100000I', bytearray(400004), 4, False)\nassert len(v) == 100000 and v[-1] == 0\n";
        let ticket = "import struct\nclass K: pass\nt, i, k = struct._pack('<I', (K(),))\nfor n in range(2000): pass\nassert struct._pack(t, 3) == b'\\x03\\x00\\x00\\x00'\n";
        let state = |vm: &Vm| job_state(vm, job::STRUCT);
        let parked = |src| session_with(src, 1361, |vm| state(vm).is_some(), stdlib);
        for src in [scan, emit, ticket] {
            let mut vm = parked(src);
            assert!(state(&vm).is_some(), "{src}");
            let mut restored = restore_with(&mut vm, stdlib).expect("genuine state restores");
            restored.set_fuel(None);
            assert!(matches!(restored.resume(), Exit::Complete(_)), "{src}");
        }
        for (src, word, bad) in [
            (scan, W_I, u64::MAX),
            (scan, W_END, 1),
            (scan, W_I0, 0),
            (scan, W_CH, 1),
            (scan, W_PASS, 3),
            (scan, W_RES, 1),
            (scan, MODE, 3),
            (scan, COUNT, 2),
            (scan, SINGLE, 3),
            (emit, W_O, 100_001),
            (emit, BASE, u64::MAX),
            (emit, SIZE, 1),
            (emit, LEN, 100_001),
            (emit, AT, 400_001),
            (emit, CODE, u64::MAX),
            (emit, REPEAT, 100_001),
            (ticket, REPEAT, 0),
        ]
        .into_iter()
        .chain((REPEAT + 1..JOB_WORDS).map(|i| (emit, i, 1)))
        {
            let mut vm = parked(src);
            let (r, n) = state(&vm).expect("struct job");
            vm.heap.set_raw(r, n + 2 + word as u32, bad).expect("word");
            assert_eq!(
                restore_with(&mut vm, stdlib).err(),
                Some(SnapError::Corrupt("native step")),
                "word {word} = {bad}"
            );
        }
        for (src, slot, bad) in [
            (scan, 0, Value::NONE),
            (scan, 1, Value::NONE),
            (scan, 2, Value::TRUE),
            (scan, 3, Value::TRUE),
            (emit, 1, Value::NONE),
            (emit, 2, Value::NONE),
            (ticket, 2, Value::NONE),
            (ticket, 3, Value::TRUE),
        ] {
            let mut vm = parked(src);
            let (r, _) = state(&vm).expect("struct job");
            vm.heap.set(r, slot, bad).expect("value slot");
            assert_eq!(
                restore_with(&mut vm, stdlib).err(),
                Some(SnapError::Corrupt("native step")),
                "slot {slot}"
            );
        }
    }

    #[cfg(feature = "struct")]
    #[test]
    fn a_forged_struct_mixed_field_is_refused() {
        use mm_engine::bytes::{W_I, W_O, W_PASS, job};
        use mm_natives::structmod::{AT, BASE, CODE, REPEAT, SINGLE};
        let program = mm_compile::compile(
            &mm_parse::parse("pass\n").expect("parses"),
            mm_compile::Options::default(),
        )
        .expect("compiles");
        let stdlib: &'static [StdModule] = Box::leak(Box::new([StdModule {
            name: "struct",
            code: Box::leak(mm_compile::pack::pack(&program.encode()).into_boxed_slice()),
            packing: None,
        }]));
        let pack = "import struct\nb = b'ab' * 1_600_000\nv = struct._pack('3100000s100000x', (b,))\nassert len(v) == len(b) and v[3099998:3100002] == b'ab\\0\\0'\n";
        let unpack = "import struct\nb = bytearray(b'ab' * 1_550_000)\nv = struct._unpack('3100000s0x', b, 0, False)\nassert len(v[0]) == len(b) and v[0][-2:] == b'ab'\n";
        let state = |vm: &Vm| job_state(vm, job::STRUCT);
        let parked = |src| {
            session_with(
                src,
                1361,
                |vm| {
                    state(vm).is_some_and(|(r, n)| {
                        vm.raw(r, n + 2 + CODE as u32) == u64::from(b's')
                            && vm.raw(r, n + 2 + SINGLE as u32) != 0
                    })
                },
                stdlib,
            )
        };
        for src in [pack, unpack] {
            let mut vm = parked(src);
            assert!(state(&vm).is_some(), "park in wide s: {src}");
            let mut restored =
                restore_with(&mut vm, stdlib).expect("genuine partial copy restores");
            restored.set_fuel(None);
            assert!(matches!(restored.resume(), Exit::Complete(_)), "{src}");
            for (word, bad) in [
                (AT, 1),
                (SINGLE, u64::MAX),
                (REPEAT, 0),
                (REPEAT, 3_200_000),
                (W_O, 1),
                (W_I, 2),
                (W_PASS, 2),
            ] {
                let mut vm = parked(src);
                let (r, n) = state(&vm).expect("struct job");
                vm.heap.set_raw(r, n + 2 + word as u32, bad).expect("word");
                assert_eq!(
                    restore_with(&mut vm, stdlib).err(),
                    Some(SnapError::Corrupt("native step")),
                    "word {word} = {bad} of {src}"
                );
            }

            let mut vm = parked(src);
            let (r, _) = state(&vm).expect("struct job");
            let operand = vm.heap.get(r, 1).expect("operand");
            let (from, to) = if src == pack {
                (vm.vslot(operand, 0), 2)
            } else {
                (operand, 3)
            };
            vm.heap.set(r, to, vm.vslot(from, 0)).expect("alias slot");
            assert_eq!(
                restore_with(&mut vm, stdlib).err(),
                Some(SnapError::Corrupt("native step")),
                "alias of {src}"
            );
        }
        for (word, bad) in [(BASE, mm_core::MAX_OBJECT_BYTES), (REPEAT, 1_900_000)] {
            let mut vm = parked(unpack);
            let (r, n) = state(&vm).expect("struct job");
            vm.heap.set_raw(r, n + 2 + word as u32, bad).expect("word");
            assert_eq!(
                restore_with(&mut vm, stdlib).err(),
                Some(SnapError::Corrupt("native step")),
                "word {word} = {bad} of {unpack}"
            );
        }
    }
}
