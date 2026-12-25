import { bridge } from "./bridge.js";
import { text } from "./i18n.js";
import { errorMessage, escapeHtml } from "./util.js";

const state = {
  selected: "",
  params: "{}",
  paramsFor: "",
  sql: "",
  error: "",
  sourceId: "",
  result: null,
  busy: false,
  filter: "",
};

export function renderDynamicSql(root, appState) {
  const zh = appState.isZh;
  const allStatements = collectStatements(appState.snapshot);
  if (!allStatements.some((item) => item.key === state.selected)) {
    state.selected = allStatements[0]?.key || "";
    state.sql = "";
    state.result = null;
  }
  if (state.selected && state.paramsFor !== state.selected) {
    state.params = JSON.stringify(defaultParams(appState.snapshot, selectedStatement(allStatements)), null, 2);
    state.paramsFor = state.selected;
  }
  const current = selectedStatement(allStatements);
  const statements = filterStatements(allStatements, state.filter);
  const sources = appState.snapshot.connectedSources || [];
  if (!state.sourceId && sources.length) state.sourceId = sources[0].sourceId;
  root.innerHTML = `
    <div class="mb-split">
      <section class="mb-pane mb-left-pane">
        <div class="mb-card">
          <div class="mb-row mb-between">
            <strong>${text(zh, "XML 语句", "XML Statements")}</strong>
            <span class="mb-pill">${statements.length} / ${allStatements.length}</span>
          </div>
          <input id="ds-filter" class="mb-input" value="${escapeHtml(state.filter)}"
            placeholder="${escapeHtml(text(zh, "过滤语句 id、namespace、类型...", "Filter statement id, namespace, kind..."))}" />
          ${
            statements.length
              ? `<div id="ds-statement-list" class="mb-statement-list"></div>`
              : `<div class="mb-empty">${text(zh, "项目里还没有 Mapper XML 语句。", "No Mapper XML statements found.")}</div>`
          }
        </div>
      </section>
      <section class="mb-pane">
        <div class="mb-card">
          <div class="mb-row mb-between">
            <strong>${current ? escapeHtml(current.id) : text(zh, "选择语句", "Select a statement")}</strong>
            ${current ? `<span class="mb-pill">${escapeHtml(current.namespace || "")}</span>` : ""}
          </div>
          ${
            current
              ? `<div class="mb-empty">${escapeHtml(current.path)}</div>
                 <pre class="mb-code mb-raw-body">${escapeHtml(current.rawBody || "")}</pre>`
              : ""
          }
        </div>
        <div class="mb-card">
          <strong>${text(zh, "参数与求值", "Parameters & Evaluation")}</strong>
          <div class="mb-row">
            <select id="ds-source" class="mb-select">
              <option value="">${text(zh, "（默认数据源）", "(Default source)")}</option>
              ${sources
                .map(
                  (source) =>
                    `<option value="${escapeHtml(source.sourceId)}" ${source.sourceId === state.sourceId ? "selected" : ""}>${escapeHtml(source.name)} (${escapeHtml(source.driver)})</option>`,
                )
                .join("")}
            </select>
            <button id="ds-render" class="mb-btn primary" ${!current || state.busy ? "disabled" : ""}>${text(zh, "渲染 SQL", "Render SQL")}</button>
            <button id="ds-copy" class="mb-btn" ${!state.sql ? "disabled" : ""}>${text(zh, "复制", "Copy")}</button>
            <button id="ds-output" class="mb-btn" ${!state.sql ? "disabled" : ""}>Output</button>
            <button id="ds-run" class="mb-btn" ${!state.sql || !state.sourceId || current?.kind !== "select" ? "disabled" : ""} title="${escapeHtml(text(zh, "只能执行 SELECT", "SELECT only"))}">${text(zh, "执行", "Run")}</button>
          </div>
          <textarea id="ds-params" class="mb-textarea" spellcheck="false">${escapeHtml(state.params)}</textarea>
          <div class="mb-empty">${text(
            zh,
            "支持 if / choose / where / set / trim / foreach / include；无法安全解释的 OGNL 会直接报错。",
            "Supports if / choose / where / set / trim / foreach / include. Unsupported OGNL is rejected instead of guessed.",
          )}</div>
          ${state.error ? `<div class="mb-error-box">${escapeHtml(state.error)}</div>` : ""}
          ${state.sql ? `<pre class="mb-code mb-sql-result">${escapeHtml(state.sql)}</pre>` : ""}
          ${state.result ? resultHtml(state.result, zh) : ""}
        </div>
      </section>
    </div>
  `;
  const list = root.querySelector("#ds-statement-list");
  const drawList = () => {
    if (list) list.innerHTML = statementListHtml(statements, zh);
    bindList(root, appState, allStatements);
  };
  const filter = root.querySelector("#ds-filter");
  if (filter) {
    filter.oninput = () => {
      state.filter = filter.value;
      const filtered = filterStatements(allStatements, state.filter);
      if (list) list.innerHTML = statementListHtml(filtered, zh);
      bindList(root, appState, allStatements);
    };
  }
  drawList();
  bind(root, appState, allStatements);
}

function collectStatements(snapshot) {
  const out = [];
  for (const mapper of snapshot.xmlMappers || []) {
    for (const statement of mapper.statements || []) {
      out.push({
        key: `${mapper.path}#${statement.id}`,
        path: mapper.path,
        namespace: mapper.namespace,
        id: statement.id,
        kind: statement.kind,
        rawBody: statement.rawBody,
        resultType: statement.resultType,
        resultMap: statement.resultMap,
      });
    }
  }
  return out;
}

function selectedStatement(statements) {
  return statements.find((item) => item.key === state.selected);
}

function filterStatements(statements, filter) {
  const query = filter.trim().toLowerCase();
  if (!query) return statements;
  return statements.filter(
    (item) =>
      item.id.toLowerCase().includes(query) ||
      (item.namespace || "").toLowerCase().includes(query) ||
      item.kind.toLowerCase().includes(query),
  );
}

function statementListHtml(statements, zh) {
  if (!statements.length) {
    return `<div class="mb-empty">${text(zh, "没有匹配的语句。", "No matching statements.")}</div>`;
  }
  return statements
    .map(
      (item) => `<button class="mb-tree-row ${item.key === state.selected ? "active" : ""}" data-statement="${escapeHtml(item.key)}">
        <span class="mb-kind">${escapeHtml(item.kind)}</span>
        <span class="mb-tree-label">${escapeHtml(item.id)}</span>
      </button>`,
    )
    .join("");
}

function defaultParams(snapshot, statement) {
  if (!statement) return {};
  const mapper = (snapshot.mappers || []).find((item) => item.fqn === statement.namespace);
  const method = (mapper?.methods || []).find((item) => item.name === statement.id);
  const out = {};
  for (const param of method?.params || []) {
    out[param.name] = sampleValue(param.javaType);
  }
  return out;
}

function sampleValue(type) {
  const name = String(type || "").toLowerCase();
  if (name.includes("string") || name.includes("date")) return "";
  if (name.includes("bool")) return false;
  if (name.includes("list") || name.includes("collection") || name.includes("set")) return [];
  if (name.includes("int") || name.includes("long") || name.includes("short") || name.includes("double") || name.includes("float")) return 0;
  return null;
}

function bind(root, appState, statements) {
  const params = root.querySelector("#ds-params");
  if (params) {
    params.oninput = () => {
      state.params = params.value;
    };
  }
  const source = root.querySelector("#ds-source");
  if (source) {
    source.onchange = () => {
      state.sourceId = source.value;
      renderDynamicSql(root, appState);
    };
  }
  const render = root.querySelector("#ds-render");
  if (render) {
    render.onclick = () => evaluate(root, appState, statements);
  }
  const copy = root.querySelector("#ds-copy");
  if (copy) {
    copy.onclick = async () => {
      try {
        await bridge.rpc("copyText", { text: state.sql });
        appState.toast(text(appState.isZh, "已复制 SQL", "SQL copied"));
      } catch (error) {
        appState.toast(errorMessage(error));
      }
    };
  }
  const output = root.querySelector("#ds-output");
  if (output) {
    output.onclick = async () => {
      try {
        await bridge.rpc("sendToOutput", {
          channel: "MyBatisX-R Dynamic SQL",
          text: `${state.sql};`,
          clear: false,
        });
        appState.toast(text(appState.isZh, "已输出到 Output", "Sent to Output"));
      } catch (error) {
        appState.toast(errorMessage(error));
      }
    };
  }
  const run = root.querySelector("#ds-run");
  if (run) {
    run.onclick = async () => {
      if (!state.sourceId) return;
      state.busy = true;
      state.error = "";
      try {
        state.result = await bridge.rpc("executeSql", {
          sourceId: state.sourceId,
          sql: state.sql,
          maxRows: 100,
        });
      } catch (error) {
        state.error = errorMessage(error);
      } finally {
        state.busy = false;
        renderDynamicSql(root, appState);
      }
    };
  }
}

function bindList(root, appState, statements) {
  root.querySelectorAll("[data-statement]").forEach((button) => {
    button.onclick = () => {
      state.selected = button.dataset.statement;
      state.sql = "";
      state.result = null;
      state.error = "";
      renderDynamicSql(root, appState);
    };
  });
}

async function evaluate(root, appState, statements) {
  const current = selectedStatement(statements);
  if (!current) return;
  let params;
  try {
    params = JSON.parse(state.params || "{}");
    if (!params || Array.isArray(params) || typeof params !== "object") throw new Error("params");
  } catch {
    state.error = text(appState.isZh, "参数必须是 JSON 对象", "Parameters must be a JSON object");
    renderDynamicSql(root, appState);
    return;
  }
  state.busy = true;
  state.error = "";
  state.result = null;
  renderDynamicSql(root, appState);
  try {
    const response = await bridge.rpc("renderDynamicSql", {
      path: current.path,
      id: current.id,
      params,
    });
    state.sql = response.sql || "";
  } catch (error) {
    state.error = errorMessage(error);
    state.sql = "";
  } finally {
    state.busy = false;
    renderDynamicSql(root, appState);
  }
}

function resultHtml(result, zh) {
  const rows = result.rows || [];
  if (!result.columns?.length) {
    return `<div class="mb-pill">${text(zh, "受影响行数", "Affected")}: ${result.affected ?? 0} · ${result.elapsedMs ?? 0} ms</div>`;
  }
  return `
    <div class="mb-row">
      <span class="mb-pill">${rows.length} ${text(zh, "行", "rows")}</span>
      <span class="mb-pill">${result.elapsedMs ?? 0} ms</span>
      ${result.hasMore ? `<span class="mb-pill">${text(zh, "已截断", "truncated")}</span>` : ""}
    </div>
    <div class="mb-table-wrap">
      <table class="mb-table">
        <thead><tr>${result.columns.map((column) => `<th>${escapeHtml(column.name)}<br><small>${escapeHtml(column.typeName)}</small></th>`).join("")}</tr></thead>
        <tbody>
          ${rows
            .map(
              (row) =>
                `<tr>${row.map((cell) => `<td>${cell === null ? "<span class=mb-empty>NULL</span>" : escapeHtml(cell)}</td>`).join("")}</tr>`,
            )
            .join("")}
        </tbody>
      </table>
    </div>`;
}
