// Window capability model for Chrome's MV3 service worker.
// Chrome can keep an extension instance online while the profile has zero
// normal windows; tab-targeting operations need an explicit, typed answer
// instead of leaking Chrome's "No current window" as INTERNAL.

export const NO_WINDOW = "NO_WINDOW";
export const CREATE_WINDOW_HINT =
	"Chrome has no open window for this profile. Reopen Chrome or create a window explicitly with `ap-browser tabs new --new-window [url]`; profiles are never switched automatically.";

export function noWindowError(hint = CREATE_WINDOW_HINT) {
	return Object.assign(new Error(hint), { code: NO_WINDOW, data: { hint } });
}

function isNoWindowMessage(message) {
	return /no current window|no last focused window/i.test(String(message || ""));
}

export function normalizeWindowCapability(windows = [], focused = null) {
	const list = Array.isArray(windows) ? windows : [];
	return {
		count: list.length,
		has_window: list.length > 0,
		focused_id: focused?.id ?? null,
	};
}

export async function readWindowCapability(windowsApi) {
	const allPromise =
		typeof windowsApi?.getAll === "function"
			? windowsApi.getAll({ populate: false, windowTypes: ["normal"] }).catch(() => [])
			: Promise.resolve([]);
	const focusedPromise =
		typeof windowsApi?.getLastFocused === "function"
			? windowsApi.getLastFocused({ populate: false }).catch(() => null)
			: Promise.resolve(null);
	const [windows, focused] = await Promise.all([allPromise, focusedPromise]);
	return normalizeWindowCapability(windows, focused);
}

/**
 * Snapshot the user-visible surface without assuming a window exists.
 * `info`/profile discovery use this so a zero-window instance stays online.
 */
export async function readSurface(chromeApi) {
	const windows = await readWindowCapability(chromeApi.windows);
	const activeTab =
		windows.focused_id == null
			? null
			: await chromeApi.tabs
					.query({ active: true, windowId: windows.focused_id })
					.then((tabs) => tabs[0] || null)
					.catch(() => null);
	const allTabs = await chromeApi.tabs.query({}).catch(() => []);
	return { windows, active_tab: activeTab, open_tabs: allTabs };
}

export async function createTabForRequest(chromeApi, params = {}) {
	const active = params.active !== false;
	const url = params.url || undefined;
	if (params.new_window === true) {
		try {
			const created = await chromeApi.windows.create({ url, focused: active });
			const tab =
				created?.tabs?.[0] ||
				(await chromeApi.tabs
					.query({ active: true, windowId: created.id })
					.then((tabs) => tabs[0] || null)
					.catch(() => null));
			if (!tab) {
				throw Object.assign(new Error("window was created but no tab was returned"), {
					code: "INTERNAL",
				});
			}
			return { tab, window_id: created.id ?? tab.windowId, created_window: true };
		} catch (e) {
			if (isNoWindowMessage(e?.message)) throw noWindowError();
			throw e;
		}
	}
	const capability = await readWindowCapability(chromeApi.windows);
	if (!capability.has_window) throw noWindowError();
	try {
		const props = { active };
		if (url) props.url = url;
		const tab = await chromeApi.tabs.create(props);
		return { tab, window_id: tab.windowId, created_window: false };
	} catch (e) {
		if (isNoWindowMessage(e?.message)) throw noWindowError();
		throw e;
	}
}

export async function resolveTabForRequest(chromeApi, params = {}) {
	if (params.tab_id != null) return chromeApi.tabs.get(params.tab_id);
	const capability = await readWindowCapability(chromeApi.windows);
	if (!capability.has_window || capability.focused_id == null) throw noWindowError();
	const tabs = await chromeApi.tabs.query({
		active: true,
		windowId: capability.focused_id,
	});
	if (!tabs[0]) {
		throw Object.assign(new Error("no active tab in the focused window"), {
			code: "TAB_NOT_FOUND",
		});
	}
	return tabs[0];
}
