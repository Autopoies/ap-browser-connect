// Keyboard input model: parse "Modifier+Key" strings into CDP key events.
// The extension's press handler and node tests share this module so key
// mapping stays independent from debugger/Chrome plumbing.

export const MODIFIER_BITS = Object.freeze({
	Alt: 1,
	Control: 2,
	Meta: 4,
	Shift: 8,
});

const NAMED_KEYS = Object.freeze({
	enter: { code: "Enter", key: "Enter", vk: 13, mac: 36, text: "\r" },
	return: { code: "Enter", key: "Enter", vk: 13, mac: 36, text: "\r" },
	tab: { code: "Tab", key: "Tab", vk: 9, mac: 48, text: "\t" },
	escape: { code: "Escape", key: "Escape", vk: 27, mac: 53, text: "\x1b" },
	esc: { code: "Escape", key: "Escape", vk: 27, mac: 53, text: "\x1b" },
	backspace: { code: "Backspace", key: "Backspace", vk: 8, mac: 51, text: "\b" },
	delete: { code: "Delete", key: "Delete", vk: 46, mac: 117 },
	del: { code: "Delete", key: "Delete", vk: 46, mac: 117 },
	arrowup: { code: "ArrowUp", key: "ArrowUp", vk: 38, mac: 126 },
	up: { code: "ArrowUp", key: "ArrowUp", vk: 38, mac: 126 },
	arrowdown: { code: "ArrowDown", key: "ArrowDown", vk: 40, mac: 125 },
	down: { code: "ArrowDown", key: "ArrowDown", vk: 40, mac: 125 },
	arrowleft: { code: "ArrowLeft", key: "ArrowLeft", vk: 37, mac: 123 },
	left: { code: "ArrowLeft", key: "ArrowLeft", vk: 37, mac: 123 },
	arrowright: { code: "ArrowRight", key: "ArrowRight", vk: 39, mac: 124 },
	right: { code: "ArrowRight", key: "ArrowRight", vk: 39, mac: 124 },
	home: { code: "Home", key: "Home", vk: 36, mac: 115 },
	end: { code: "End", key: "End", vk: 35, mac: 119 },
	pageup: { code: "PageUp", key: "PageUp", vk: 33, mac: 116 },
	pagedown: { code: "PageDown", key: "PageDown", vk: 34, mac: 121 },
	space: { code: "Space", key: " ", vk: 32, mac: 49, text: " " },
	insert: { code: "Insert", key: "Insert", vk: 45, mac: 114 },
	f1: { code: "F1", key: "F1", vk: 112, mac: 122 },
	f2: { code: "F2", key: "F2", vk: 113, mac: 120 },
	f3: { code: "F3", key: "F3", vk: 114, mac: 99 },
	f4: { code: "F4", key: "F4", vk: 115, mac: 118 },
	f5: { code: "F5", key: "F5", vk: 116, mac: 96 },
	f6: { code: "F6", key: "F6", vk: 117, mac: 97 },
	f7: { code: "F7", key: "F7", vk: 118, mac: 98 },
	f8: { code: "F8", key: "F8", vk: 119, mac: 100 },
	f9: { code: "F9", key: "F9", vk: 120, mac: 101 },
	f10: { code: "F10", key: "F10", vk: 121, mac: 109 },
	f11: { code: "F11", key: "F11", vk: 122, mac: 103 },
	f12: { code: "F12", key: "F12", vk: 123, mac: 111 },
});

const PUNCTUATION = Object.freeze({
	"-": { code: "Minus", vk: 189 },
	"=": { code: "Equal", vk: 187 },
	"[": { code: "BracketLeft", vk: 219 },
	"]": { code: "BracketRight", vk: 221 },
	"\\": { code: "Backslash", vk: 220 },
	";": { code: "Semicolon", vk: 186 },
	"'": { code: "Quote", vk: 222 },
	",": { code: "Comma", vk: 188 },
	".": { code: "Period", vk: 190 },
	"/": { code: "Slash", vk: 191 },
	"`": { code: "Backquote", vk: 192 },
});

const MODIFIER_ALIASES = Object.freeze({
	alt: "Alt",
	option: "Alt",
	opt: "Alt",
	control: "Control",
	ctrl: "Control",
	meta: "Meta",
	cmd: "Meta",
	command: "Meta",
	shift: "Shift",
});

function keyError(message) {
	return Object.assign(new Error(message), { code: "INVALID_KEY" });
}

function namedKey(name) {
	return NAMED_KEYS[name.toLowerCase()] || null;
}

function charSpec(ch, shift) {
	const chars = [...ch];
	if (chars.length !== 1) return null;
	let key = ch;
	let code = "";
	let vk = ch.toUpperCase().charCodeAt(0);
	if (/[a-z]/i.test(ch)) {
		const upper = ch.toUpperCase();
		key = shift ? upper : ch;
		code = `Key${upper}`;
		vk = upper.charCodeAt(0);
	} else if (/[0-9]/.test(ch)) {
		code = `Digit${ch}`;
		vk = ch.charCodeAt(0);
	} else if (PUNCTUATION[ch]) {
		code = PUNCTUATION[ch].code;
		vk = PUNCTUATION[ch].vk;
	} else {
		code = "";
	}
	const text = !/[a-z]/i.test(ch) || shift ? key : ch;
	return { code, key, vk, text };
}

function eventFor(spec, modifiers, text) {
	const event = {
		code: spec.code,
		key: spec.key,
		windowsVirtualKeyCode: spec.vk,
		modifiers,
	};
	if (spec.mac != null) event.nativeVirtualKeyCode = spec.mac;
	if (text) event.text = text;
	return event;
}

/**
 * Parse a user key string into either key events or an insertText fallback.
 * Returns `{mode:"key-events", events:[...]}` or `{mode:"insert-text", text}`.
 */
export function parseKeyInput(input) {
	if (typeof input !== "string" || input.length === 0) {
		throw keyError("key input must not be empty");
	}
	const asNamed = namedKey(input);
	if (asNamed) {
		const down = eventFor(asNamed, 0, asNamed.text || undefined);
		const up = eventFor(asNamed, 0);
		delete up.text;
		return { mode: "key-events", events: [{ type: "keyDown", ...down }, { type: "keyUp", ...up }] };
	}
	if (!input.includes("+")) {
		if ([...input].length === 1) {
			const spec = charSpec(input, false);
			return {
				mode: "key-events",
				events: [
					{ type: "keyDown", ...eventFor(spec, 0, spec.text) },
					{ type: "keyUp", ...eventFor(spec, 0) },
				],
			};
		}
		return { mode: "insert-text", text: input };
	}

	const parts = input.split("+").map((part) => part.trim());
	if (parts.some((part) => !part)) throw keyError(`invalid key combination: ${input}`);
	const mainRaw = parts.pop();
	let modifiers = 0;
	for (const raw of parts) {
		const name = MODIFIER_ALIASES[raw.toLowerCase()];
		if (!name) throw keyError(`unknown modifier '${raw}' in '${input}'`);
		modifiers |= MODIFIER_BITS[name];
	}
	const shift = (modifiers & MODIFIER_BITS.Shift) !== 0;
	let spec = namedKey(mainRaw);
	if (!spec && [...mainRaw].length === 1) spec = charSpec(mainRaw, shift);
	if (!spec) throw keyError(`unknown key '${mainRaw}' in '${input}'`);
	const hasCommandModifier = (modifiers & (MODIFIER_BITS.Control | MODIFIER_BITS.Meta | MODIFIER_BITS.Alt)) !== 0;
	const text = hasCommandModifier ? undefined : spec.text;
	const down = eventFor(spec, modifiers, text);
	const up = eventFor(spec, modifiers);
	return {
		mode: "key-events",
		events: [
			{ type: "keyDown", ...down },
			{ type: "keyUp", ...up },
		],
	};
}

/**
 * Dispatch parsed input through a narrow sender: `(method, params) => Promise`.
 * The caller owns focus emulation / debugger attachment.
 */
export async function dispatchKeyInput(input, sendCommand) {
	const parsed = parseKeyInput(input);
	if (parsed.mode === "insert-text") {
		await sendCommand("Input.insertText", { text: parsed.text });
		return { dispatched: true, mode: "insert-text", input };
	}
	for (const event of parsed.events) {
		await sendCommand("Input.dispatchKeyEvent", event);
	}
	return { dispatched: true, mode: "key-events", input, events: parsed.events.length };
}
