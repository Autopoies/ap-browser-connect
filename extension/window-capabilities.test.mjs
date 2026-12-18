import assert from "node:assert/strict";
import test from "node:test";
import {
	CREATE_WINDOW_HINT,
	NO_WINDOW,
	createTabForRequest,
	normalizeWindowCapability,
	readSurface,
	readWindowCapability,
	resolveTabForRequest,
} from "./window-capabilities.mjs";

function fakeChrome({ windows = [], focused = null, tabs = [], failCreate = null, failFocused = null } = {}) {
	const calls = [];
	const tab = { id: 7, windowId: 1, active: true, url: "https://example.test/", title: "Example" };
	return {
		calls,
		chrome: {
			windows: {
				async getAll(options) {
					calls.push({ api: "windows.getAll", options });
					return windows;
				},
				async getLastFocused(options) {
					calls.push({ api: "windows.getLastFocused", options });
					if (failFocused) throw new Error(failFocused);
					return focused;
				},
				async create(props) {
					calls.push({ api: "windows.create", props });
					if (failCreate) throw new Error(failCreate);
					return { id: 9, tabs: [{ ...tab, id: 11, windowId: 9, url: props.url || "" }] };
				},
			},
			tabs: {
				async query(query) {
					calls.push({ api: "tabs.query", query });
					if (query.active && query.windowId === 1) return [tab];
					if (query.active && query.windowId === 9) return [{ ...tab, id: 11, windowId: 9 }];
					return tabs;
				},
				async get(id) {
					calls.push({ api: "tabs.get", id });
					return { ...tab, id };
				},
				async create(props) {
					calls.push({ api: "tabs.create", props });
					if (failCreate) throw new Error(failCreate);
					return { ...tab, id: 99, url: props.url || "" };
				},
			},
		},
	};
}

test("window capability reports zero windows without throwing", async () => {
	const h = fakeChrome({ windows: [], focused: null, failFocused: "No last focused window" });
	const capability = await readWindowCapability(h.chrome.windows);
	assert.deepEqual(capability, { count: 0, has_window: false, focused_id: null });
	assert.deepEqual(normalizeWindowCapability([{ id: 1 }], { id: 1 }), {
		count: 1,
		has_window: true,
		focused_id: 1,
	});
});

test("readSurface stays window-safe when no window exists", async () => {
	const h = fakeChrome({ windows: [], focused: null, failFocused: "No last focused window" });
	const surface = await readSurface(h.chrome);
	assert.equal(surface.windows.has_window, false);
	assert.equal(surface.active_tab, null);
	assert.deepEqual(surface.open_tabs, []);
});

test("tabs new returns NO_WINDOW with explicit create-window hint, never auto-creates or switches", async () => {
	const h = fakeChrome({ windows: [], focused: null, failFocused: "No last focused window" });
	await assert.rejects(createTabForRequest(h.chrome, { url: "https://x.test/" }), (e) => {
		assert.equal(e.code, NO_WINDOW);
		assert.equal(e.data.hint, CREATE_WINDOW_HINT);
		assert.match(e.message, /tabs new --new-window/);
		return true;
	});
	assert.equal(h.calls.some((c) => c.api === "tabs.create" || c.api === "windows.create"), false);

	const created = await createTabForRequest(h.chrome, {
		url: "https://x.test/",
		new_window: true,
	});
	assert.equal(created.created_window, true);
	assert.equal(created.window_id, 9);
	assert.equal(created.tab.id, 11);
	const create = h.calls.find((c) => c.api === "windows.create");
	assert.deepEqual(create.props, { url: "https://x.test/", focused: true });
});

test("Chrome's raw No current window error is normalized to NO_WINDOW", async () => {
	const h = fakeChrome({
		windows: [{ id: 1 }],
		focused: { id: 1 },
		failCreate: "No current window",
	});
	await assert.rejects(createTabForRequest(h.chrome, { url: "https://x.test/" }), {
		code: NO_WINDOW,
	});
});

test("resolveTabForRequest fails typed when no window and keeps explicit tab lookup working", async () => {
	const empty = fakeChrome({ windows: [], focused: null, failFocused: "No last focused window" });
	await assert.rejects(resolveTabForRequest(empty.chrome, {}), { code: NO_WINDOW });
	const explicit = await resolveTabForRequest(empty.chrome, { tab_id: 42 });
	assert.equal(explicit.id, 42);

	const normal = fakeChrome({ windows: [{ id: 1 }], focused: { id: 1 } });
	const active = await resolveTabForRequest(normal.chrome, {});
	assert.equal(active.id, 7);
});
