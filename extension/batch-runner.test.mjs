import assert from "node:assert/strict";
import test from "node:test";
import { runBatchSequence } from "./batch-runner.mjs";

function harness() {
	const calls = [];
	const predicates = new Map();
	const tabs = { 7: { id: 7, windowId: 1 }, 8: { id: 8, windowId: 2 } };
	const deps = {
		async resolveTab(params = {}) {
			const id = params.tab_id ?? 7;
			if (!tabs[id]) throw Object.assign(new Error("no window"), { code: "NO_WINDOW" });
			return tabs[id];
		},
		async prepareTab(tab) {
			calls.push({ kind: "prepare", tab: tab.id });
		},
		async dispatchStep(method, params, tab) {
			calls.push({ kind: "dispatch", method, params, tab: tab?.id });
			if (method === "fail") throw Object.assign(new Error("boom"), { code: "FAILED" });
			return { data: { method, params } };
		},
		async evaluate(tab, expression) {
			calls.push({ kind: "evaluate", tab: tab.id, expression });
			return predicates.get(expression) ?? true;
		},
		mergeFilters: (a, b) => ({ merged: [a, b] }),
	};
	return { calls, deps, predicates };
}

test("runs ordinary steps in order, supports aliases, and merges filters via state", async () => {
	const h = harness();
	h.deps.dispatchStep = async (method, params, tab) => {
		h.calls.push({ kind: "dispatch", method, params, tab: tab?.id });
		if (method === "state.snapshot") return { data: { elements: [] }, meta: { filters: { removed_nodes: 1 } } };
		return { data: { ok: true } };
	};
	const state = { operatedTab: null, tabId: null, filters: [1], lastTab: null, filterMeta: null };
	const out = await runBatchSequence([{ method: "state" }, { method: "echo" }], state, h.deps);
	assert.equal(out.stopped, false);
	assert.equal(out.results.length, 2);
	assert.equal(out.results[0].ok, true);
	assert.equal(out.results[0].meta.filters.removed_nodes, 1);
	const dispatchCall = h.calls.find((c) => c.kind === "dispatch");
	assert.equal(dispatchCall.method, "state.snapshot");
	assert.deepEqual(dispatchCall.params._filters, [1]);
	assert.equal(state.lastTab.id, 7);
	assert.deepEqual(state.filterMeta, { merged: [null, { removed_nodes: 1 }] });
});

test("stops on error by default and can continue when requested", async () => {
	const h = harness();
	const state = { operatedTab: null, tabId: 7, filters: null, lastTab: null, filterMeta: null };
	const stopped = await runBatchSequence(
		[{ method: "fail" }, { method: "after" }],
		state,
		h.deps,
	);
	assert.equal(stopped.stopped, true);
	assert.equal(stopped.results.length, 1);
	assert.equal(stopped.results[0].error.code, "FAILED");

	const continued = await runBatchSequence(
		[{ method: "fail" }, { method: "after" }],
		{ operatedTab: null, tabId: 7, filters: null, lastTab: null, filterMeta: null },
		h.deps,
		{ stopOnError: false },
	);
	assert.equal(continued.stopped, false);
	assert.equal(continued.results.length, 2);
	assert.equal(continued.results[1].ok, true);
});

test("foreach expands per-item steps and evaluates item predicates", async () => {
	const h = harness();
	const state = { operatedTab: { id: 7, windowId: 1 }, tabId: null, filters: null, lastTab: null, filterMeta: null };
	// Mark the second item false via an item_when expression; both are evaluated
	// through the injected page evaluator.
	h.deps.evaluate = async (_tab, expression) => !expression.includes("skipMe");
	const out = await runBatchSequence(
		[
			{
				method: "foreach",
				params: {
					items: [
						{ when: "true", steps: [{ method: "first" }] },
						{ when: "skipMe", steps: [{ method: "second" }] },
						{ steps: [{ method: "third" }] },
					],
				},
			},
		],
		state,
		h.deps,
	);
	const data = out.results[0].data;
	assert.equal(data.total, 3);
	assert.equal(data.executed, 2);
	assert.equal(data.failed, 0);
	assert.equal(data.skipped, 1);
	assert.equal(data.stopped, false);
	assert.deepEqual(
		h.calls.filter((c) => c.kind === "dispatch").map((c) => c.method),
		["first", "third"],
	);
});

test("foreach stops at the first failed item and reports it", async () => {
	const h = harness();
	const state = { operatedTab: { id: 7, windowId: 1 }, tabId: null, filters: null, lastTab: null, filterMeta: null };
	const out = await runBatchSequence(
		[
			{
				method: "foreach",
				params: {
					items: [
						{ steps: [{ method: "one" }] },
						{ steps: [{ method: "fail" }] },
						{ steps: [{ method: "never" }] },
					],
				},
			},
		],
		state,
		h.deps,
	);
	const data = out.results[0].data;
	assert.equal(data.stopped, true);
	assert.equal(data.stopped_at, 1);
	assert.equal(data.failed, 1);
	assert.equal(data.items.length, 2);
	assert.equal(data.items[1].ok, false);
	assert.equal(data.items[1].error.code, "FAILED");
	assert.equal(h.calls.some((c) => c.kind === "dispatch" && c.method === "never"), false);
});

test("foreach when=false skips the whole loop without touching the page", async () => {
	const h = harness();
	const state = { operatedTab: { id: 7, windowId: 1 }, tabId: null, filters: null, lastTab: null, filterMeta: null };
	h.deps.evaluate = async () => false;
	const out = await runBatchSequence(
		[
			{
				method: "foreach",
				params: {
					when: "false",
					items: [{ steps: [{ method: "one" }] }, { steps: [{ method: "two" }] }],
				},
			},
		],
		state,
		h.deps,
	);
	const data = out.results[0].data;
	assert.equal(data.skipped, 2);
	assert.equal(data.executed, 0);
	assert.equal(data.skipped_reason, "when_false");
	assert.equal(h.calls.some((c) => c.kind === "dispatch"), false);
});
