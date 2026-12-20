import assert from "node:assert/strict";
import { test } from "node:test";
import {
	Bad, type HintGroup, type HostError, type HostErrorKind, type HostException, type HostValue,
	hostError, MAX_DEPTH, type Session, toJs, Tuple,
} from "../src/core.ts";

test("toJs rejects cycles and excessive depth but permits shared values", () => {
	const list: HostValue[] = [];
	const fields = new Map<string, HostValue>([["child", list]]);
	list.push(new Tuple([fields]));
	assert.throws(() => toJs(list), { name: "Bad", message: /cyclic/ });
	list.length = 0;
	list.push({ child: list });
	assert.throws(() => toJs(list), Bad);
	list.length = 0;
	assert.deepEqual(toJs([fields, fields]), [{ child: [] }, { child: [] }]);
	let deep: HostValue = null;
	for (let i = 0; i < MAX_DEPTH + 2; i++) deep = [deep];
	assert.throws(() => toJs(deep), { name: "Bad", message: /nested too deep/ });
});

test("hostError only forwards known engine error kinds", () => {
	const kind: HostErrorKind = "NotADirectoryError";
	assert.equal(hostError({ kind, message: "bad path" }).kind, kind);
	assert.equal(hostError({ kind: "other", message: "bad" }).kind, "RuntimeError");
});

// Compile-time assertions: reject misspelled keys even where the types are consumed.
type Accepts<T, U extends T> = U;
type ValidGroup = Accepts<Parameters<Session["setHint"]>[0], HintGroup>;
// @ts-expect-error not a HostErrorKind
type InvalidKind = Accepts<HostError["kind"], "ImportError">;
// @ts-expect-error custom classes are not exception bases
type InvalidBase = Accepts<HostException["base"], "tools.Error">;
// @ts-expect-error group keys are not module names
type InvalidHint = Accepts<Parameters<Session["setHint"]>[0], "pandas">;
