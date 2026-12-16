import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";

import { buildPointExpression, normalizeEndpoint } from "./input-point.mjs";
import { runDrag } from "./drag.mjs";

test("normalizeEndpoint accepts selectors, {selector}, and numeric {x,y}", () => {
	assert.deepEqual(normalizeEndpoint("#a", "from"), { kind: "selector", selector: "#a" });
	assert.deepEqual(normalizeEndpoint({ selector: " #b " }, "to"), {
		kind: "selector",
		selector: "#b",
	});
	assert.deepEqual(normalizeEndpoint({ x: "12.5", y: 8 }, "from"), {
		kind: "point",
		x: 12.5,
		y: 8,
	});
	assert.throws(() => normalizeEndpoint("", "from"), /drag from/);
	assert.throws(() => normalizeEndpoint({ x: "nope", y: 1 }, "to"), /drag to/);
});

test("point expression resolves top-level and iframe selectors plus visibility errors", () => {
	const rect = { left: 10, top: 20, width: 30, height: 40 };
	const element = {
		getBoundingClientRect: () => rect,
		scrollIntoView: () => {},
	};
	const document = {
		querySelector: () => element,
		defaultView: { getComputedStyle: () => ({ visibility: "visible", display: "block" }) },
	};
	const value = vm.runInContext(
		buildPointExpression("#a"),
		vm.createContext({ document }),
	);
	assert.deepEqual(JSON.parse(value), { x: 25, y: 40, w: 30, h: 40 });

	const frameDocument = {
		querySelector: () => element,
		defaultView: { getComputedStyle: () => ({ visibility: "visible", display: "block" }) },
	};
	const withFrame = {
		querySelector: () => ({
			contentDocument: frameDocument,
			getBoundingClientRect: () => ({ left: 100, top: 200, width: 500, height: 400 }),
		}),
	};
	const framed = vm.runInContext(
		buildPointExpression("#a", "iframe#f"),
		vm.createContext({ document: withFrame }),
	);
	assert.deepEqual(JSON.parse(framed), { x: 125, y: 240, w: 30, h: 40 });

	assert.throws(
		() =>
			vm.runInContext(
				buildPointExpression("#missing"),
				vm.createContext({ document: { querySelector: () => null } }),
			),
		/APB_INPUT:SELECTOR_NO_MATCH/,
	);
	assert.throws(
		() =>
			vm.runInContext(
				buildPointExpression("#hidden"),
				vm.createContext({
					document: {
						querySelector: () => ({
							getBoundingClientRect: () => ({ left: 0, top: 0, width: 0, height: 0 }),
							scrollIntoView: () => {},
						}),
						defaultView: { getComputedStyle: () => ({ visibility: "hidden", display: "none" }) },
					},
				}),
			),
		/APB_INPUT:NOT_VISIBLE/,
	);
});

test("runDrag dispatches press, interpolated moves, and release", async () => {
	const calls = [];
	const deps = {
		sendCommand: async (_target, method, params) => {
			calls.push({ method, params });
			return {};
		},
		withFocusEmulation: async (_id, _send, fn) => fn(),
		sleep: async () => {},
	};
	const result = await runDrag(
		{ id: 3 },
		{
			from: { x: 10, y: 20 },
			to: { x: 110, y: 120 },
			steps: 4,
			duration_ms: 40,
			hold_ms: 0,
		},
		deps,
	);
	const input = calls.filter((call) => call.method === "Input.dispatchMouseEvent");
	assert.equal(input.length, 7); // moved + pressed + 4 moves + released
	assert.equal(input[0].params.type, "mouseMoved");
	assert.equal(input[1].params.type, "mousePressed");
	assert.equal(input[1].params.buttons, 1);
	assert.equal(input[2].params.x, 35);
	assert.equal(input[5].params.x, 110);
	assert.equal(input[5].params.y, 120);
	assert.equal(input[6].params.type, "mouseReleased");
	assert.equal(input[6].params.buttons, 0);
	assert.deepEqual(result.from, { x: 10, y: 20 });
	assert.deepEqual(result.to, { x: 110, y: 120 });
	assert.equal(result.steps, 4);
});

test("runDrag resolves selector endpoints inside a frame via Runtime.evaluate", async () => {
	const calls = [];
	let resolves = 0;
	const deps = {
		sendCommand: async (_target, method, params) => {
			calls.push({ method, params });
			if (method === "Runtime.evaluate") {
				resolves += 1;
				return {
					result: {
						value: JSON.stringify(resolves === 1 ? { x: 5, y: 6 } : { x: 50, y: 60 }),
					},
				};
			}
			return {};
		},
		withFocusEmulation: async (_id, _send, fn) => fn(),
		sleep: async () => {},
	};
	const result = await runDrag(
		{ id: 3 },
		{
			from: "#a",
			to: { selector: "#b" },
			frame_selector: "iframe#canvas",
			steps: 1,
			duration_ms: 0,
			hold_ms: 0,
		},
		deps,
	);
	assert.equal(resolves, 2);
	assert.ok(calls[0].params.expression.includes("iframe#canvas"));
	assert.deepEqual(result.from, { x: 5, y: 6 });
	assert.deepEqual(result.to, { x: 50, y: 60 });
});
