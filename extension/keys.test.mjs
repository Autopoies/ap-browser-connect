import assert from "node:assert/strict";
import test from "node:test";
import { MODIFIER_BITS, dispatchKeyInput, parseKeyInput } from "./keys.mjs";

test("modifier combinations use CDP modifiers bitmask and named-key metadata", () => {
	const metaHome = parseKeyInput("Meta+Home");
	assert.equal(metaHome.mode, "key-events");
	const [down, up] = metaHome.events;
	assert.equal(down.type, "keyDown");
	assert.equal(down.modifiers, MODIFIER_BITS.Meta);
	assert.equal(down.code, "Home");
	assert.equal(down.key, "Home");
	assert.equal(down.windowsVirtualKeyCode, 36);
	assert.equal(down.nativeVirtualKeyCode, 115);
	assert.equal(down.text, undefined);
	assert.equal(up.type, "keyUp");
	assert.equal(up.modifiers, MODIFIER_BITS.Meta);
	assert.equal(up.code, "Home");

	const metaUp = parseKeyInput("Meta+ArrowUp");
	const [upDown] = metaUp.events;
	assert.equal(upDown.modifiers, MODIFIER_BITS.Meta);
	assert.equal(upDown.code, "ArrowUp");
	assert.equal(upDown.key, "ArrowUp");
	assert.equal(upDown.windowsVirtualKeyCode, 38);
	assert.equal(upDown.nativeVirtualKeyCode, 126);

	const combined = parseKeyInput("Ctrl+Shift+ArrowRight");
	assert.equal(
		combined.events[0].modifiers,
		MODIFIER_BITS.Control | MODIFIER_BITS.Shift,
	);
	assert.equal(combined.events[0].code, "ArrowRight");
	assert.equal(combined.events[0].windowsVirtualKeyCode, 39);
});

test("modifier aliases parse case-insensitively and reject unknown modifiers/keys", () => {
	const cmd = parseKeyInput("cmd+a");
	assert.equal(cmd.events[0].modifiers, MODIFIER_BITS.Meta);
	assert.equal(cmd.events[0].code, "KeyA");
	assert.equal(cmd.events[0].key, "a");
	assert.equal(cmd.events[0].windowsVirtualKeyCode, 65);
	assert.equal(cmd.events[0].text, undefined);

	assert.throws(() => parseKeyInput("Hyper+Home"), /unknown modifier/);
	assert.throws(() => parseKeyInput("Meta+NoSuchKey"), /unknown key/);
	assert.throws(() => parseKeyInput("Meta+"), /invalid key combination/);
	assert.throws(() => parseKeyInput(""), /must not be empty/);
});

test("Shift+letter produces uppercase text; plain text keeps insertText fallback", () => {
	const shifted = parseKeyInput("Shift+A");
	assert.equal(shifted.events[0].key, "A");
	assert.equal(shifted.events[0].text, "A");
	assert.equal(shifted.events[0].modifiers, MODIFIER_BITS.Shift);

	const plain = parseKeyInput("hello");
	assert.deepEqual(plain, { mode: "insert-text", text: "hello" });
	const single = parseKeyInput("x");
	assert.equal(single.mode, "key-events");
	assert.equal(single.events[0].key, "x");
	assert.equal(single.events[0].text, "x");
});

test("dispatchKeyInput sends each CDP event in order and reports dispatch only", async () => {
	const calls = [];
	const result = await dispatchKeyInput("Meta+Home", async (method, params) => {
		calls.push({ method, params });
	});
	assert.equal(result.dispatched, true);
	assert.equal(result.mode, "key-events");
	assert.equal(calls.length, 2);
	assert.equal(calls[0].method, "Input.dispatchKeyEvent");
	assert.equal(calls[0].params.type, "keyDown");
	assert.equal(calls[0].params.modifiers, 4);
	assert.equal(calls[1].params.type, "keyUp");

	const calls2 = [];
	const inserted = await dispatchKeyInput("multi word", async (method, params) => {
		calls2.push({ method, params });
	});
	assert.equal(inserted.mode, "insert-text");
	assert.deepEqual(calls2, [{ method: "Input.insertText", params: { text: "multi word" } }]);
});
