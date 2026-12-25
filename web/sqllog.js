import { bridge } from "./bridge.js";
import { text } from "./i18n.js";
import { errorMessage, escapeHtml } from "./util.js";

export function renderSqlLog(root, state) {
  const zh = state.isZh;
  const log = state.log;
  const snapshot = state.snapshot;
  if (!log.dialect) log.dialect = snapshot.defaultDialect || "mysql";
  if (!log.sourceId && snapshot.connectedSources.length) {
    log.sourceId = snapshot.connectedSources[0].sourceId;
  }
  root.innerHTML = `
    <div class="mb-card">
      <div class="mb-row">
        <select id="sql-dialect" class="mb-select">
          ${dialectOptions(log.dialect)}
        </select>
        <input id="sql-ignored" class="mb-input" style="flex:1" value="${escapeHtml(log.ignored)}"
          placeholder="${escapeHtml(text(zh, "忽略表名（逗号分隔，如 sys_log）", "Ignore tables (comma-separated)"))}" />
        <button class="mb-btn primary" data-action="restore">${text(zh, "还原可执行 SQL", "Restore SQL")}</button>
        <button class="mb-btn" data-action="clipboard">${text(zh, "从剪贴板导入", "From Clipboard")}</button>
        <button class="mb-btn" data-action="refresh-sources">${text(zh, "刷新数据源", "Refresh Sources")}</button>
        ${sourceOptions(snapshot, log.sourceId, zh)}
        <button class="mb-btn" data-action="copy-all">${text(zh, "复制全部", "Copy All")}</button>
        <button class="mb-btn" data-action="output">${text(zh, "输出到 Output", "Output Tab")}</button>
      </div>
      <div id="sql-summary"></div>
      <textarea id="sql-log-input" class="mb-textarea"
        placeholder="${escapeHtml(text(zh, "粘贴 MyBatis Preparing / Parameters 日志...", "Paste MyBatis Preparing / Parameters log here..."))}"></textarea>
      <div id="sql-results"></div>
    </div>
  `;

  const input = root.querySelector("#sql-log-input");
  const ignored = root.querySelector("#sql-ignored");
  const dialect = root.querySelector("#sql-dialect");
  input.value = log.raw;
  input.oninput = () => {
    log.raw = input.value;
  };
  ignored.oninput = () => {
    log.ignored = ignored.value;
  };
  dialect.onchange = () => {
    log.dialect = dialect.value;
  };

  const draw = () => {
    root.querySelector("#sql-summary").innerHTML = summaryHtml(log.summary, zh) + parseErrorsHtml(log.parseErrors, zh);
    root.querySelector("#sql-results").innerHTML = entriesHtml(log, zh);
  };

  root.onclick = async (event) => {
    const action = event.target.closest("[data-action]")?.dataset.action;
    if (action) {
      try {
        if (action === "restore") {
          const response = await bridge.rpc("convertSqlLog", {
            log: input.value,
            dialect: log.dialect,
            ignoredTables: ignored.value,
          });
          log.entries = response.entries || [];
          log.summary = response.summary || null;
          log.parseErrors = response.errors || [];
          log.results = {};
          log.errors = {};
          draw();
        } else if (action === "clipboard") {
          const response = await bridge.rpc("readClipboardLog", {
            dialect: log.dialect,
            ignoredTables: ignored.value,
          });
          log.raw = response.raw || "";
          log.entries = response.entries || [];
          log.summary = response.summary || null;
          log.parseErrors = response.errors || [];
          log.results = {};
          log.errors = {};
          input.value = log.raw;
          draw();
        } else if (action === "refresh-sources") {
          state.snapshot = await bridge.rpc("refreshIndex");
          state.toast(text(zh, "数据源已刷新", "Sources refreshed"));
          renderSqlLog(root, state);
        } else if (action === "copy-all") {
          await copyAll(log, state);
        } else if (action === "output") {
          await sendAllToOutput(log, state);
        }
      } catch (error) {
        state.toast(errorMessage(error));
      }
      return;
    }
    const button = event.target.closest("[data-entry-action]");
    if (!button) return;
    const index = Number(button.dataset.index);
    const entry = log.entries[index];
    if (!entry) return;
    try {
      if (button.dataset.entryAction === "copy") {
        await bridge.rpc("copyText", { text: `${entry.executableSql};` });
        state.toast(text(zh, "已复制 SQL", "SQL copied"));
      } else if (button.dataset.entryAction === "run") {
        if (!log.sourceId) throw new Error(text(zh, "请选择数据源", "Choose a data source"));
        button.disabled = true;
        delete log.errors[index];
        log.results[index] = await bridge.rpc("executeSql", {
          sourceId: log.sourceId,
          sql: entry.executableSql,
          maxRows: 100,
        });
        draw();
      } else if (button.dataset.entryAction === "console") {
        if (!log.sourceId) throw new Error(text(zh, "请选择数据源", "Choose a data source"));
        await bridge.rpc("openInDbConsole", {
          sourceId: log.sourceId,
          sql: entry.executableSql,
        });
        state.toast(text(zh, "已在查询控制台打开", "Opened in Query Console"));
      } else if (button.dataset.entryAction === "output") {
        await bridge.rpc("sendToOutput", {
          channel: "MyBatisX-R SQL Log",
          text: `${entry.executableSql};`,
          clear: false,
        });
        state.toast(text(zh, "已输出到 Output", "Sent to Output"));
      }
    } catch (error) {
      log.errors[index] = errorMessage(error);
      draw();
    }
  };

  const sourceSelect = root.querySelector("#sql-source");
  if (sourceSelect) {
    sourceSelect.onchange = () => {
      log.sourceId = sourceSelect.value;
    };
  }
  draw();
}

function dialectOptions(current) {
  return [
    ["mysql", "MySQL"],
    ["postgresql", "PostgreSQL"],
    ["oracle", "Oracle"],
    ["sqlserver", "SQL Server"],
  ]
    .map(([value, label]) => `<option value="${value}" ${value === current ? "selected" : ""}>${label}</option>`)
    .join("");
}

function sourceOptions(snapshot, current, zh) {
  if (!snapshot.connectedSources.length) return "";
  return `
    <select id="sql-source" class="mb-select">
      <option value="">${text(zh, "（默认数据源）", "(Default source)")}</option>
      ${snapshot.connectedSources
        .map(
          (source) =>
            `<option value="${escapeHtml(source.sourceId)}" ${source.sourceId === current ? "selected" : ""}>${escapeHtml(source.name)} (${escapeHtml(source.driver)})</option>`,
        )
        .join("")}
    </select>`;
}

function parseErrorsHtml(errors, zh) {
  if (!errors?.length) return "";
  return `<div class="mb-error-box">${errors.map((error) => escapeHtml(error)).join("<br>")}</div>`;
}

function summaryHtml(summary, zh) {
  if (!summary?.total) return "";
  return `<span class="mb-pill">Total ${summary.total} · SEL ${summary.selectCount} · INS ${summary.insertCount} · UPD ${summary.updateCount} · DEL ${summary.deleteCount}</span>`;
}

function entriesHtml(log, zh) {
  if (!log.entries.length) {
    return `<div class="mb-empty">${text(zh, "还原后将在这里显示可执行 SQL。", "Restored statements appear here.")}</div>`;
  }
  return log.entries
    .map((entry, index) => {
      const result = log.results[index];
      const error = log.errors[index];
      return `
        <div class="mb-sql-entry">
          <div class="mb-row mb-between">
            <div class="mb-row">
              <span class="mb-pill">#${index + 1}</span>
              <span class="mb-kind">${escapeHtml(entry.kind || "sql")}</span>
            </div>
            <div class="mb-row">
              <button class="mb-btn" data-entry-action="copy" data-index="${index}">${text(zh, "复制 SQL", "Copy SQL")}</button>
              <button class="mb-btn primary" data-entry-action="run" data-index="${index}" ${["insert", "update", "delete"].includes(entry.kind) ? `disabled title="${escapeHtml(text(zh, "写语句请在查询控制台里执行", "Run statements that write from the Console"))}"` : ""}>${text(zh, "执行 SQL", "Run on DB")}</button>
              <button class="mb-btn" data-entry-action="console" data-index="${index}">${text(zh, "查询控制台", "Console")}</button>
              <button class="mb-btn" data-entry-action="output" data-index="${index}">Output</button>
            </div>
          </div>
          <pre class="mb-code">${escapeHtml(entry.executableSql)}</pre>
          ${
            entry.rawParameters
              ? `<details><summary class="mb-empty">${text(zh, "原始参数", "Raw parameters")}</summary><pre class="mb-code">${escapeHtml(entry.rawParameters)}</pre></details>`
              : ""
          }
          ${error ? `<div class="mb-error-box">${escapeHtml(error)}</div>` : ""}
          ${result ? queryResultHtml(result, zh) : ""}
        </div>`;
    })
    .join("");
}

function queryResultHtml(result, zh) {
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
    <div class="mb-query-wrap">
      <table class="mb-query">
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

async function copyAll(log, state) {
  if (!log.entries.length) return;
  await bridge.rpc("copyText", {
    text: log.entries.map((entry) => `${entry.executableSql};`).join("\n\n"),
  });
  state.toast(text(state.isZh, "已复制全部 SQL", "Copied all SQL"));
}

async function sendAllToOutput(log, state) {
  if (!log.entries.length) return;
  await bridge.rpc("sendToOutput", {
    channel: "MyBatisX-R SQL Log",
    text: log.entries.map((entry, index) => `-- #${index + 1}\n${entry.executableSql};`).join("\n\n"),
    clear: true,
  });
  state.toast(text(state.isZh, "已输出到 Output", "Sent to Output"));
}
