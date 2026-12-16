// `drag` extension method: native mouse drag from one point to another via
// CDP Input.dispatchMouseEvent, with focus emulation so background tabs work.
// Endpoints are CSS selectors (optionally inside a same-origin iframe) or
// explicit {x, y} viewport coordinates.

import { normalizeEndpoint, resolveEndpointPoint } from "./input-point.mjs";

function numberParam(value, fallback, min, max) {
	const n =
		value === undefined || value === null || value === "" ? Number.NaN : Number(value);
	if (!Number.isFinite(n)) return fallback;
	return Math.min(Math.max(n, min), max);
}

export async function runDrag(tab, params, deps) {
	const { sendCommand, withFocusEmulation, sleep } = deps;
	const from = normalizeEndpoint(params.from, "from");
	const to = normalizeEndpoint(params.to, "to");
	const frameSelector = String(params.frame_selector || "").trim();
	const requestedSteps = Math.trunc(
		numberParam(params.steps, 12, 1, 120),
	);
	const durationMs = numberParam(params.duration_ms, 300, 0, 5000);
	const holdMs = numberParam(params.hold_ms, 60, 0, 2000);

	const a = await resolveEndpointPoint(
		tab.id,
		from,
		frameSelector,
		sendCommand,
		{ scroll: false },
	);
	const b = await resolveEndpointPoint(
		tab.id,
		to,
		frameSelector,
		sendCommand,
		{ scroll: false },
	);

	await withFocusEmulation(tab.id, sendCommand, async () => {
		await sendCommand({ tabId: tab.id }, "Input.dispatchMouseEvent", {
			type: "mouseMoved",
			x: a.x,
			y: a.y,
		});
		await sendCommand({ tabId: tab.id }, "Input.dispatchMouseEvent", {
			type: "mousePressed",
			x: a.x,
			y: a.y,
			button: "left",
			buttons: 1,
			clickCount: 1,
		});
		if (holdMs > 0) await sleep(holdMs);
		for (let i = 1; i <= requestedSteps; i += 1) {
			const t = i / requestedSteps;
			await sendCommand({ tabId: tab.id }, "Input.dispatchMouseEvent", {
				type: "mouseMoved",
				x: Math.round((a.x + (b.x - a.x) * t) * 100) / 100,
				y: Math.round((a.y + (b.y - a.y) * t) * 100) / 100,
				button: "left",
				buttons: 1,
			});
			if (durationMs > 0) await sleep(durationMs / requestedSteps);
		}
		await sendCommand({ tabId: tab.id }, "Input.dispatchMouseEvent", {
			type: "mouseReleased",
			x: b.x,
			y: b.y,
			button: "left",
			buttons: 0,
			clickCount: 1,
		});
	});

	return {
		dragged: true,
		from: { x: a.x, y: a.y },
		to: { x: b.x, y: b.y },
		steps: requestedSteps,
		duration_ms: durationMs,
		hold_ms: holdMs,
	};
}
