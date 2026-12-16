import assert from "node:assert/strict";
import test from "node:test";
import vm from "node:vm";

import {
	UPLOAD_MAX_FILES,
	buildUploadResolveExpression,
	normalizeUploadFiles,
	runUpload,
} from "./upload.mjs";

const runExpression = (expression, document) =>
	vm.runInContext(expression, vm.createContext({ document }));

test("normalizeUploadFiles accepts paths and enforces absolute/count limits", () => {
	assert.deepEqual(normalizeUploadFiles("/tmp/a.pptx"), ["/tmp/a.pptx"]);
	assert.deepEqual(normalizeUploadFiles([" /tmp/a.pptx ", "/tmp/b.pdf"]), [
		"/tmp/a.pptx",
		"/tmp/b.pdf",
	]);
	assert.deepEqual(normalizeUploadFiles("C:\\temp\\a.pptx"), ["C:\\temp\\a.pptx"]);
	assert.throws(() => normalizeUploadFiles([]), /at least one file/);
	assert.throws(() => normalizeUploadFiles("relative/a.pptx"), /absolute path/);
	assert.throws(() => normalizeUploadFiles(["ok"].concat(Array(UPLOAD_MAX_FILES).fill("/tmp/x"))), /at most 10/);
	assert.throws(() => normalizeUploadFiles(""), /non-empty path|at least one/);
});

test("upload resolve expression handles top document, iframes, and non-file inputs", () => {
	const fileInput = { tagName: "INPUT", type: "file" };
	const found = runExpression(
		buildUploadResolveExpression("input[type=file]"),
		{ querySelector: () => fileInput },
	);
	assert.equal(found, fileInput);

	assert.throws(
		() =>
			runExpression(buildUploadResolveExpression("input", "#frame"), {
				querySelector: () => null,
			}),
		/APB_UPLOAD:FRAME_NOT_FOUND/,
	);
	assert.throws(
		() =>
			runExpression(buildUploadResolveExpression("input", "#frame"), {
				querySelector: () => ({ contentDocument: null }),
			}),
		/APB_UPLOAD:FRAME_INACCESSIBLE/,
	);
	assert.throws(
		() =>
			runExpression(buildUploadResolveExpression("input"), {
				querySelector: () => null,
			}),
		/APB_UPLOAD:SELECTOR_NO_MATCH/,
	);
	assert.throws(
		() =>
			runExpression(buildUploadResolveExpression("div"), {
				querySelector: () => ({ tagName: "DIV", type: "" }),
			}),
		/APB_UPLOAD:NOT_FILE_INPUT/,
	);
	assert.equal(
		runExpression(buildUploadResolveExpression(".picker-input", "#frame"), {
			querySelector: () => ({ contentDocument: { querySelector: () => fileInput } }),
		}),
		fileInput,
	);
});

test("runUpload direct mode resolves the input node and sets files by objectId", async () => {
	const calls = [];
	const deps = {
		sendCommand: async (target, method, params) => {
			calls.push({ target, method, params });
			if (method === "Runtime.evaluate") {
				return {
					result: {
						type: "object",
						subtype: "node",
						className: "HTMLInputElement",
						objectId: "obj-1",
					},
				};
			}
			return {};
		},
		addEventListener: () => {},
		removeEventListener: () => {},
		withFocusEmulation: async (_id, _send, fn) => fn(),
	};
	const result = await runUpload(
		{ id: 7 },
		{ selector: "input[type=file]", frame_selector: "iframe#f", files: "/tmp/a.pptx" },
		deps,
	);
	assert.equal(result.uploaded, true);
	assert.equal(result.mode, "direct");
	assert.equal(result.files, 1);
	assert.equal(calls.length, 2);
	assert.equal(calls[0].method, "Runtime.evaluate");
	assert.equal(calls[0].params.returnByValue, false);
	assert.ok(calls[0].params.expression.includes("iframe#f"));
	assert.equal(calls[1].method, "DOM.setFileInputFiles");
	assert.deepEqual(calls[1].params, { files: ["/tmp/a.pptx"], objectId: "obj-1" });
});

test("runUpload maps marked JS exceptions and CDP failures to structured codes", async () => {
	const exceptionDeps = {
		sendCommand: async () => ({
			exceptionDetails: {
				exception: { description: "Error: APB_UPLOAD:NOT_FILE_INPUT: bad target" },
			},
		}),
		addEventListener: () => {},
		removeEventListener: () => {},
		withFocusEmulation: async (_id, _send, fn) => fn(),
	};
	await assert.rejects(
		runUpload({ id: 7 }, { selector: "div", files: "/tmp/a.pptx" }, exceptionDeps),
		{ code: "NOT_FILE_INPUT", message: "bad target" },
	);

	const failureDeps = {
		sendCommand: async (_target, method) => {
			if (method === "Runtime.evaluate") {
				return { result: { type: "object", subtype: "node", objectId: "obj-2" } };
			}
			throw new Error("ENOENT: no such file");
		},
		addEventListener: () => {},
		removeEventListener: () => {},
		withFocusEmulation: async (_id, _send, fn) => fn(),
	};
	await assert.rejects(
		runUpload({ id: 7 }, { selector: "input", files: "/tmp/missing.pptx" }, failureDeps),
		(error) => error.code === "UPLOAD_FAILED" && /DOM.setFileInputFiles failed/.test(error.message),
	);
});

test("runUpload chooser mode intercepts the file chooser, sets backendNodeId, and cleans up", async () => {
	const calls = [];
	let listener = null;
	const deps = {
		sendCommand: async (_target, method, params) => {
			calls.push({ method, params });
			if (method === "Runtime.evaluate") {
				return { result: { value: JSON.stringify({ x: 100, y: 50 }) } };
			}
			if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
				queueMicrotask(() => {
					listener?.({ tabId: 7 }, "Page.fileChooserOpened", { backendNodeId: 42 });
				});
			}
			return {};
		},
		addEventListener: (fn) => {
			listener = fn;
		},
		removeEventListener: (fn) => {
			if (listener === fn) listener = null;
		},
		withFocusEmulation: async (_id, _send, fn) => fn(),
	};
	const result = await runUpload(
		{ id: 7 },
		{
			selector: "input[type=file]",
			frame_selector: "iframe.picker",
			trigger_selector: "#uploadButtonId",
			files: ["/tmp/a.pptx"],
			timeout_ms: 2000,
		},
		deps,
	);
	assert.equal(result.uploaded, true);
	assert.equal(result.mode, "chooser");
	const interceptOn = calls.find(
		(call) => call.method === "Page.setInterceptFileChooserDialog" && call.params.enabled === true,
	);
	assert.ok(interceptOn);
	const setCall = calls.find((call) => call.method === "DOM.setFileInputFiles");
	assert.deepEqual(setCall.params, { files: ["/tmp/a.pptx"], backendNodeId: 42 });
	const last = calls[calls.length - 1];
	assert.equal(last.method, "Page.setInterceptFileChooserDialog");
	assert.equal(last.params.enabled, false);
	assert.equal(listener, null);
});

test("runUpload chooser mode disables interception when setting files fails", async () => {
	const calls = [];
	let listener = null;
	const deps = {
		sendCommand: async (_target, method, params) => {
			calls.push({ method, params });
			if (method === "Runtime.evaluate") {
				return { result: { value: JSON.stringify({ x: 10, y: 10 }) } };
			}
			if (method === "Input.dispatchMouseEvent" && params.type === "mouseReleased") {
				queueMicrotask(() => {
					listener?.({ tabId: 7 }, "Page.fileChooserOpened", { backendNodeId: 9 });
				});
			}
			if (method === "DOM.setFileInputFiles") throw new Error("denied by browser");
			return {};
		},
		addEventListener: (fn) => {
			listener = fn;
		},
		removeEventListener: () => {
			listener = null;
		},
		withFocusEmulation: async (_id, _send, fn) => fn(),
	};
	await assert.rejects(
		runUpload(
			{ id: 7 },
			{ selector: "input", trigger_selector: "#browse", files: "/tmp/a.pptx" },
			deps,
		),
		(error) => error.code === "UPLOAD_FAILED" && /chooser input/.test(error.message),
	);
	const last = calls[calls.length - 1];
	assert.equal(last.method, "Page.setInterceptFileChooserDialog");
	assert.equal(last.params.enabled, false);
	assert.equal(listener, null);
});
