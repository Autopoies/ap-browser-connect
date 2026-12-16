// `upload` extension method: set local file path(s) on a file input via CDP
// DOM.setFileInputFiles. Direct mode targets the input node directly (top-level
// document or same-origin iframe). Chooser mode (`trigger_selector`) intercepts
// the browser file chooser opened by a real native click, which drives uploads
// that only react to a user-triggered chooser (e.g. Google Picker).

import {
	codeError,
	parseMarkedException,
	resolveEndpointPoint,
} from "./input-point.mjs";

export const UPLOAD_MAX_FILES = 10;

export function normalizeUploadFiles(files) {
	const list = Array.isArray(files)
		? files
		: typeof files === "string"
			? [files]
			: [];
	if (list.length === 0) {
		throw codeError("BAD_ARG", "upload requires at least one file path");
	}
	if (list.length > UPLOAD_MAX_FILES) {
		throw codeError("BAD_ARG", `upload accepts at most ${UPLOAD_MAX_FILES} files`);
	}
	return list.map((value, index) => {
		if (typeof value !== "string" || !value.trim()) {
			throw codeError("BAD_ARG", `upload file ${index + 1} must be a non-empty path`);
		}
		const path = value.trim();
		const absolute =
			path.startsWith("/") ||
			/^[A-Za-z]:[\\/]/.test(path) ||
			path.startsWith("\\\\");
		if (!absolute) {
			throw codeError("BAD_ARG", `upload file ${index + 1} must be an absolute path: ${path}`);
		}
		return path;
	});
}

export function buildUploadResolveExpression(selector, frameSelector = "") {
	return `(() => {
    const sel = ${JSON.stringify(selector)};
    const frameSel = ${JSON.stringify(frameSelector || "")};
    let doc = document;
    if (frameSel) {
      const frame = document.querySelector(frameSel);
      if (!frame) throw new Error("APB_UPLOAD:FRAME_NOT_FOUND: no iframe matches " + frameSel);
      let cdoc = null;
      try { cdoc = frame.contentDocument; } catch (_) { cdoc = null; }
      if (!cdoc) throw new Error("APB_UPLOAD:FRAME_INACCESSIBLE: iframe is cross-origin: " + frameSel);
      doc = cdoc;
    }
    const el = doc.querySelector(sel);
    if (!el) throw new Error("APB_UPLOAD:SELECTOR_NO_MATCH: selector matched nothing: " + sel);
    if (String(el.tagName || "").toUpperCase() !== "INPUT" || el.type !== "file") {
      throw new Error("APB_UPLOAD:NOT_FILE_INPUT: matched element is not <input type=file>: " + sel);
    }
    return el;
  })()`;
}

function firstLine(error) {
	return String(error?.message || error || "unknown error").split("\n")[0];
}

export async function runUpload(tab, params, deps) {
	const { sendCommand, addEventListener, removeEventListener, withFocusEmulation } = deps;
	const selector = String(params.selector || "").trim();
	if (!selector) throw codeError("BAD_ARG", "upload requires selector");
	const frameSelector = String(params.frame_selector || "").trim();
	const triggerSelector = String(params.trigger_selector || "").trim();
	const files = normalizeUploadFiles(params.files);

	if (!triggerSelector) {
		// Direct mode: resolve the file input node, then set files by objectId.
		const evaluated = await sendCommand({ tabId: tab.id }, "Runtime.evaluate", {
			expression: buildUploadResolveExpression(selector, frameSelector),
			returnByValue: false,
			awaitPromise: false,
			userGesture: true,
		});
		if (evaluated?.exceptionDetails) {
			throw parseMarkedException(evaluated.exceptionDetails, "APB_UPLOAD");
		}
		const objectId = evaluated?.result?.objectId;
		if (!objectId || evaluated?.result?.subtype !== "node") {
			throw codeError("SELECTOR_NO_MATCH", `selector matched no file input: ${selector}`);
		}
		try {
			await sendCommand({ tabId: tab.id }, "DOM.setFileInputFiles", { files, objectId });
		} catch (error) {
			throw codeError("UPLOAD_FAILED", `DOM.setFileInputFiles failed: ${firstLine(error)}`);
		}
		return {
			uploaded: true,
			mode: "direct",
			files: files.length,
			selector,
			frame_selector: frameSelector || null,
		};
	}

	// Chooser mode: enable file-chooser interception, click the trigger with
	// native input events, then set files on the opened input's backendNodeId.
	const timeoutMs = Math.min(
		Math.max(Number(params.timeout_ms) || 5000, 100),
		60000,
	);
	const point = await resolveEndpointPoint(
		tab.id,
		{ kind: "selector", selector: triggerSelector },
		frameSelector,
		sendCommand,
		{ scroll: true },
	);
	let listener = null;
	let timer = null;
	const chooser = new Promise((resolve, reject) => {
		listener = (source, method, eventParams) => {
			if (source?.tabId !== tab.id || method !== "Page.fileChooserOpened") return;
			if (timer) clearTimeout(timer);
			resolve(eventParams || {});
		};
		addEventListener(listener);
		timer = setTimeout(() => {
			reject(
				codeError("UPLOAD_FAILED", `file chooser did not open within ${timeoutMs} ms`),
			);
		}, timeoutMs);
	});
	chooser.catch(() => {});
	try {
		try {
			await sendCommand({ tabId: tab.id }, "Page.setInterceptFileChooserDialog", {
				enabled: true,
			});
		} catch (error) {
			throw codeError(
				"UPLOAD_FAILED",
				`Page.setInterceptFileChooserDialog failed: ${firstLine(error)}`,
			);
		}
		await withFocusEmulation(tab.id, sendCommand, async () => {
			await sendCommand({ tabId: tab.id }, "Input.dispatchMouseEvent", {
				type: "mouseMoved",
				x: point.x,
				y: point.y,
			});
			await sendCommand({ tabId: tab.id }, "Input.dispatchMouseEvent", {
				type: "mousePressed",
				x: point.x,
				y: point.y,
				button: "left",
				buttons: 1,
				clickCount: 1,
			});
			await sendCommand({ tabId: tab.id }, "Input.dispatchMouseEvent", {
				type: "mouseReleased",
				x: point.x,
				y: point.y,
				button: "left",
				buttons: 0,
				clickCount: 1,
			});
		});
		const opened = await chooser;
		const backendNodeId = opened.backendNodeId;
		if (!backendNodeId) {
			throw codeError("UPLOAD_FAILED", "file chooser opened without a backendNodeId");
		}
		try {
			await sendCommand({ tabId: tab.id }, "DOM.setFileInputFiles", {
				files,
				backendNodeId,
			});
		} catch (error) {
			throw codeError(
				"UPLOAD_FAILED",
				`DOM.setFileInputFiles failed on chooser input: ${firstLine(error)}`,
			);
		}
		return {
			uploaded: true,
			mode: "chooser",
			files: files.length,
			selector,
			trigger_selector: triggerSelector,
			frame_selector: frameSelector || null,
		};
	} finally {
		if (listener) removeEventListener(listener);
		if (timer) clearTimeout(timer);
		await sendCommand({ tabId: tab.id }, "Page.setInterceptFileChooserDialog", {
			enabled: false,
		}).catch(() => {});
	}
}
