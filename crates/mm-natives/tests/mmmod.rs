//! Tests for cold `_mm.*` natives moved from `mm-engine` to `mm-natives`.
#![allow(clippy::expect_used, reason = "tests")]

use mm_core::Value;
use mm_engine::vm::{CallArgs, Raised, Vm, VmConfig};

fn call(vm: &mut Vm, f: fn(&mut Vm, CallArgs) -> Result<Value, Raised>, args: &[Value]) -> Value {
    let a = vm.push_call_args(args);
    f(vm, a).expect("returns")
}

/// Keyword-only names stay keyword-only when they come from a one-shot
/// iterator, which a second collection would find empty.
#[test]
fn signature_reads_each_name_list_once() {
    let mut vm = Vm::new(VmConfig {
        natives: &mm_natives::BUNDLE,
        ..VmConfig::default()
    })
    .expect("vm");
    let name = vm.new_str("f").expect("str");
    let (a, b) = (vm.new_str("a").expect("str"), vm.new_str("b").expect("str"));
    let params = vm.new_list(&[a]).expect("list");
    let params = vm.vm_get_iter(params).expect("iter");
    let kwonly = vm.new_list(&[b]).expect("list");
    let kwonly = vm.vm_get_iter(kwonly).expect("iter");
    let args = [
        name,
        name,
        params,
        kwonly,
        Value::NONE,
        Value::NONE,
        Value::NONE,
    ];
    call(&mut vm, mm_natives::mmmod::mm_signature, &args);
    let ci = vm.code_synth()[0];
    let code = &vm.code_obj(ci).expect("code").code;
    assert_eq!(code.params.argcount, 1);
    assert_eq!(&*code.varnames[1], "b");
}

/// Only a host function under a dotted name: never another builtin.
#[test]
fn os_function_returns_no_other_builtin() {
    let mut vm = Vm::new(VmConfig {
        natives: &mm_natives::BUNDLE,
        ..VmConfig::default()
    })
    .expect("vm");
    for n in ["print", "len", "open"] {
        let n = vm.new_str(n).expect("str");
        assert_eq!(
            call(&mut vm, mm_natives::mmmod::mm_os_function, &[n]),
            Value::NONE
        );
    }
}
