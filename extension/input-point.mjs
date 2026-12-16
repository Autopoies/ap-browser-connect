// Shared helpers for extension input methods that act on viewport coordinates
// (file-chooser trigger clicks, native mouse drags). Pure modules so they can
// be unit-tested without Chrome.

export function codeError(code, message) {
	return Object.assign(new Error(message), { code });
}

// Normalize a drag endpoint: CSS selector string, {selector}, or {x, y}.
export function normalizeEndpoint(raw, label) {
	if (typeof raw === "string" && raw.trim()) {
		return { kind: "selector", selector: raw.trim() };
	}
	if (raw && typeof raw === "object") {
		if (raw.x !== undefined && raw.y !== undefined) {
			const x = Number(raw.x);
			const y = Number(raw.y);
			if (Number.isFinite(x) && Number.isFinite(y)) return { kind: "point", x, y };
		}
		if (typeof raw.selector === "string" && raw.selector.trim()) {
			return { kind: "selector", selector: raw.selector.trim() };
		}
	}
	throw codeError(
		"BAD_ARG",
		`drag ${label} must be a CSS selector string, {selector}, or {x, y}`,
	);
}

// Resolve an element (optionally inside a same-origin iframe) to the center
// point in the top-level viewport. Throws APB_INPUT:<CODE>:<message> errors
// that parseMarkedException maps back to structured error codes.
export function buildPointExpression(selector, frameSelector = "", options = {}) {
	const scroll = options.scroll !== false;
	return `(() => {
    const sel = ${JSON.stringify(selector)};
    const frameSel = ${JSON.stringify(frameSelector || "")};
    const doScroll = ${scroll ? "true" : "false"};
    let doc = document;
    let ox = 0;
    let oy = 0;
    if (frameSel) {
      const frame = document.querySelector(frameSel);
      if (!frame) throw new Error("APB_INPUT:FRAME_NOT_FOUND: no iframe matches " + frameSel);
      let cdoc = null;
      try { cdoc = frame.contentDocument; } catch (_) { cdoc = null; }
      if (!cdoc) throw new Error("APB_INPUT:FRAME_INACCESSIBLE: iframe is cross-origin: " + frameSel);
      const fr = frame.getBoundingClientRect();
      ox = fr.left;
      oy = fr.top;
      doc = cdoc;
    }
    const el = doc.querySelector(sel);
    if (!el) throw new Error("APB_INPUT:SELECTOR_NO_MATCH: selector matched nothing: " + sel);
    if (doScroll) el.scrollIntoView({ block: "center", behavior: "instant" });
    const r = el.getBoundingClientRect();
    const style = (doc.defaultView || window).getComputedStyle(el);
    if (
      r.width < 1 ||
      r.height < 1 ||
      style.visibility === "hidden" ||
      style.display === "none" ||
      style.opacity === "0"
    ) {
      throw new Error("APB_INPUT:NOT_VISIBLE: target is not visible: " + sel);
    }
    return JSON.stringify({
      x: Math.round((ox + r.left + r.width / 2) * 100) / 100,
      y: Math.round((oy + r.top + r.height / 2) * 100) / 100,
      w: Math.round(r.width * 100) / 100,
      h: Math.round(r.height * 100) / 100,
    });
  })()`;
}

export function parseMarkedException(exceptionDetails, marker = "APB_INPUT") {
	const description =
		exceptionDetails?.exception?.description ||
		exceptionDetails?.text ||
		"JavaScript exception";
	const match = String(description).match(
		new RegExp(`${marker}:([A-Z_]+):\\s*([^\\n]*)`),
	);
	if (match) return codeError(match[1], match[2].trim() || description);
	return codeError("JS_EXCEPTION", description);
}

export async function resolveEndpointPoint(
	tabId,
	endpoint,
	frameSelector,
	sendCommand,
	options = {},
) {
	if (endpoint.kind === "point") return { x: endpoint.x, y: endpoint.y };
	const evaluated = await sendCommand({ tabId }, "Runtime.evaluate", {
		expression: buildPointExpression(endpoint.selector, frameSelector, options),
		returnByValue: true,
	});
	if (evaluated?.exceptionDetails) {
		throw parseMarkedException(evaluated.exceptionDetails);
	}
	const value = evaluated?.result?.value;
	let parsed;
	try {
		parsed = typeof value === "string" ? JSON.parse(value) : null;
	} catch (_) {
		parsed = null;
	}
	if (!parsed || !Number.isFinite(Number(parsed.x)) || !Number.isFinite(Number(parsed.y))) {
		throw codeError("JS_EXCEPTION", "point expression returned invalid coordinates");
	}
	return {
		x: Number(parsed.x),
		y: Number(parsed.y),
		...(Number.isFinite(Number(parsed.w)) ? { w: Number(parsed.w) } : {}),
		...(Number.isFinite(Number(parsed.h)) ? { h: Number(parsed.h) } : {}),
	};
}
