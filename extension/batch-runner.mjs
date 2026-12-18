// Batch step runner: sequential adapter steps plus control-flow (`foreach`)
// with per-item predicates. It is independent from Chrome/background so the
// adapter engine can be tested without a browser.

import { resolveBatchStepTab } from "./filter-enforcement.mjs";
import { buildBatchStepParams } from "./runtime-helpers.mjs";

const METHOD_ALIASES = Object.freeze({
	state: "state.snapshot",
	download: "download.browser",
});

function stepError(e) {
	const error = {
		code: e?.code || "INTERNAL",
		message: e?.message || String(e),
	};
	if (e?.data !== undefined) error.data = e.data;
	return error;
}

function resolveMethod(step) {
	const raw = step.method || step.cmd;
	return METHOD_ALIASES[raw] || raw;
}

async function evaluatePredicate(tab, expression, deps) {
	const value = await deps.evaluate(
		tab,
		`(() => { const v = (${expression}); return v === undefined ? false : Boolean(v); })()`,
	);
	return value === true;
}

async function predicateTab(state, deps) {
	if (state.operatedTab) return state.operatedTab;
	return deps.resolveTab(state.tabId != null ? { tab_id: state.tabId } : {});
}

async function runForeach(params, state, deps) {
	const items = Array.isArray(params.items) ? params.items : [];
	if (!Array.isArray(params.items)) {
		throw Object.assign(new Error("foreach.items must be an array"), { code: "BAD_PARAMS" });
	}
	const when = params.when;
	if (when) {
		const tab = await predicateTab(state, deps);
		const ok = await evaluatePredicate(tab, when, deps);
		if (!ok) {
			return {
				items: [],
				total: items.length,
				executed: 0,
				failed: 0,
				skipped: items.length,
				stopped: false,
				skipped_reason: "when_false",
			};
		}
	}
	const outcomes = [];
	let executed = 0;
	let failedCount = 0;
	let skippedCount = 0;
	let stopped = false;
	let stopIndex = null;
	for (let index = 0; index < items.length; index += 1) {
		const item = items[index];
		const itemSteps = Array.isArray(item?.steps) ? item.steps : [];
		if (item?.when) {
			const tab = await predicateTab(state, deps);
			const ok = await evaluatePredicate(tab, item.when, deps);
			if (!ok) {
				skippedCount += 1;
				outcomes.push({ index, ok: true, skipped: true, reason: "when_false" });
				continue;
			}
		}
		executed += 1;
		const sub = await runBatchSequence(itemSteps, state, deps, {
			stopOnError: item?.stop_on_error !== false,
		});
		const failure = sub.results.find((r) => !r.ok);
		if (failure) {
			failedCount += 1;
			outcomes.push({ index, ok: false, error: failure.error, results: sub.results });
			if (params.stop_on_error !== false) {
				stopped = true;
				stopIndex = index;
				break;
			}
		} else {
			outcomes.push({ index, ok: true, results: sub.results });
		}
	}
	return {
		items: outcomes,
		total: items.length,
		executed,
		failed: failedCount,
		skipped: skippedCount,
		stopped,
		stopped_at: stopIndex,
	};
}

/**
 * Run a list of batch steps. `state` is mutable and shared across nested
 * foreach iterations: `{ operatedTab, tabId, filters, lastTab, filterMeta }`.
 * `deps` hides environment: `{ resolveTab, prepareTab, dispatchStep, evaluate }`.
 */
export async function runBatchSequence(steps, state, deps, options = {}) {
	const stopOnError = options.stopOnError !== false;
	const results = [];
	for (const step of steps || []) {
		const stepMethod = resolveMethod(step);
		const stepParams = buildBatchStepParams(step, state.tabId);
		if (Array.isArray(state.filters)) stepParams._filters = state.filters;
		try {
			if (stepMethod === "foreach") {
				const data = await runForeach(stepParams, state, deps);
				results.push({ ok: true, data });
				continue;
			}
			const isMeta = stepMethod === "ping" || stepMethod === "info";
			let lastTab = state.lastTab;
			if (!isMeta) {
				state.lastTab = null;
				lastTab = await resolveBatchStepTab(stepMethod, stepParams, deps.resolveTab);
				state.lastTab = lastTab;
				if (lastTab) await deps.prepareTab(lastTab);
			}
			const r = await deps.dispatchStep(stepMethod, stepParams, lastTab || state.operatedTab);
			const stepResult = { ok: true, data: r.data };
			if (r.meta?.filters) {
				stepResult.meta = { filters: r.meta.filters };
				state.filterMeta = mergeFilters(state.filterMeta, r.meta.filters, deps);
			}
			results.push(stepResult);
		} catch (e) {
			const stepResult = { ok: false, error: stepError(e) };
			if (e?.filterMeta) {
				stepResult.meta = { filters: e.filterMeta };
				state.filterMeta = mergeFilters(state.filterMeta, e.filterMeta, deps);
			}
			results.push(stepResult);
			if (stopOnError) return { results, stopped: true };
		}
	}
	return { results, stopped: false };
}

function mergeFilters(current, next, deps) {
	if (typeof deps.mergeFilters === "function") return deps.mergeFilters(current, next);
	return next;
}
