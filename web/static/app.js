(() => {
  "use strict";

  const state = {
    status: null,
    config: null,
    decodes: [],
    slots: [],
    logs: [],
    eventsSource: null,
    radioBusy: false,
  };

  const el = {
    statusDot: document.getElementById("status-dot"),
    statusBadge: document.getElementById("status-badge"),
    radioBadge: document.getElementById("radio-badge"),
    pskrBadge: document.getElementById("pskr-badge"),
    btnPskrFlush: document.getElementById("btn-pskr-flush"),
    utcClock: document.getElementById("utc-clock"),
    slotProgressBar: document.getElementById("slot-progress-bar"),
    slotSec: document.getElementById("slot-sec"),
    globalError: document.getElementById("global-error"),

    btnStart: document.getElementById("btn-start"),
    btnStop: document.getElementById("btn-stop"),
    btnRestart: document.getElementById("btn-restart"),

    btnFreqLock: document.getElementById("btn-freq-lock"),
    bandBtns: Array.from(document.querySelectorAll(".band-btn")),
    quickFreqInput: document.getElementById("quick-freq-input"),
    btnQuickTune: document.getElementById("btn-quick-tune"),
    quickRadioMode: document.getElementById("quick-radio-mode"),
    quickRxant: document.getElementById("quick-rxant"),
    quickRfgain: document.getElementById("quick-rfgain"),
    btnRfgainDown: document.getElementById("btn-rfgain-down"),
    btnRfgainUp: document.getElementById("btn-rfgain-up"),
    quickProfile: document.getElementById("quick-profile"),
    quickHybridExp: document.getElementById("quick-hybrid-exp"),
    wrapQuickHybridExp: document.getElementById("wrap-quick-hybrid-exp"),
    meterSText: document.getElementById("meter-s-text"),
    meterDbmText: document.getElementById("meter-dbm-text"),
    meterBarFill: document.getElementById("meter-bar-fill"),
    meterBarPeak: document.getElementById("meter-bar-peak"),
    meterPeakText: document.getElementById("meter-peak-text"),

    statCurSlot: document.getElementById("stat-cur-slot"),
    statLastSlot: document.getElementById("stat-last-slot"),
    statTotal: document.getElementById("stat-total"),
    statSlots: document.getElementById("stat-slots"),
    statRadio: document.getElementById("stat-radio"),

    bandCanvas: document.getElementById("band-canvas"),
    bandHint: document.getElementById("band-hint"),

    filterText: document.getElementById("filter-text"),
    filterCq: document.getElementById("filter-cq"),
    autoScroll: document.getElementById("auto-scroll"),
    filterCount: document.getElementById("filter-count"),
    btnExport: document.getElementById("btn-export"),
    btnClear: document.getElementById("btn-clear"),
    decodeScroll: document.getElementById("decode-scroll"),
    decodeTbody: document.getElementById("decode-tbody"),

    logCount: document.getElementById("log-count"),
    activeCmd: document.getElementById("active-cmd"),
    logPre: document.getElementById("log-pre"),

    discoverHost: document.getElementById("discover-host"),
    btnDiscover: document.getElementById("btn-discover"),
    discoverResults: document.getElementById("discover-results"),

    configForm: document.getElementById("config-form"),
    configError: document.getElementById("config-error"),
    btnSaveOnly: document.getElementById("btn-save-only"),
    btnResetForm: document.getElementById("btn-reset-form"),
    fieldStation: document.getElementById("field-station"),
    fieldFreq: document.getElementById("field-freq"),
    fieldAnt: document.getElementById("field-ant"),
    cfgProfile: document.getElementById("cfg-profile"),
    cfgHybridExp: document.getElementById("cfg-hybrid-exp"),
    wrapHybridExp: document.getElementById("wrap-hybrid-exp"),

    toastContainer: document.getElementById("toast-container"),
  };

  function toast(msg, kind = "ok") {
    const node = document.createElement("div");
    node.className = `toast ${kind}`;
    node.textContent = msg;
    el.toastContainer.appendChild(node);
    setTimeout(() => node.remove(), 3500);
  }

  function escapeHtml(str) {
    return String(str)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  // Tab switching
  document.querySelectorAll(".tab").forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = btn.dataset.tab;
      document.querySelectorAll(".tab").forEach((b) => b.classList.toggle("active", b === btn));
      document.getElementById("view-decodes").classList.toggle("active", target === "decodes");
      document.getElementById("view-config").classList.toggle("active", target === "config");
      if (target === "decodes") {
        drawBandActivity();
      }
    });
  });

  // UTC clock & 15s FT8 slot progress
  function updateClock() {
    const now = new Date();
    const hh = String(now.getUTCHours()).padStart(2, "0");
    const mm = String(now.getUTCMinutes()).padStart(2, "0");
    const ss = String(now.getUTCSeconds()).padStart(2, "0");
    el.utcClock.textContent = `${hh}:${mm}:${ss}`;

    const slotSec = (now.getUTCSeconds() % 15) + now.getUTCMilliseconds() / 1000;
    const pct = Math.min(100, (slotSec / 15) * 100);
    el.slotProgressBar.style.width = `${pct.toFixed(1)}%`;
    el.slotSec.textContent = `${Math.floor(slotSec)}s`;
  }
  setInterval(updateClock, 250);
  updateClock();

  // Status rendering
  function renderStatus(status) {
    state.status = status;
    if (!status) return;

    const st = status.state || "stopped";
    el.statusDot.className = "brand-dot";
    el.statusBadge.className = "badge";

    if (st === "running") {
      el.statusDot.classList.add("running");
      el.statusBadge.classList.add("badge-ok");
      el.statusBadge.textContent = "运行中";
    } else if (st === "starting" || st === "reconnecting") {
      el.statusDot.classList.add("starting");
      el.statusBadge.classList.add("badge-warn");
      el.statusBadge.textContent = st === "reconnecting" ? "重连中..." : "连接中...";
    } else if (st === "error") {
      el.statusDot.classList.add("error");
      el.statusBadge.classList.add("badge-err");
      el.statusBadge.textContent = "异常";
    } else {
      el.statusBadge.classList.add("badge-muted");
      el.statusBadge.textContent = st === "stopping" ? "停止中..." : "已停止";
    }

    el.btnStart.disabled = Boolean(status.running);
    el.btnStop.disabled = !status.running && st !== "reconnecting";

    if (status.connection) {
      const c = status.connection;
      const rs = status.radio_state;
      const parts = [];
      if (c.station) parts.push(c.station);
      if (c.slice_freq_mhz) parts.push(`${c.slice_freq_mhz} MHz ${c.slice_mode || ""}`.trim());
      parts.push(`DAX ${c.dax_channel}`);
      const badgeText = parts.join(" · ");
      el.radioBadge.textContent = badgeText;
      const extraParts = [];
      if (rs?.rxant) extraParts.push(rs.rxant);
      if (rs?.rfgain !== null && rs?.rfgain !== undefined) extraParts.push(`RF ${formatDb(rs.rfgain)}`);
      const extraText = extraParts.length ? ` · ${extraParts.join(" · ")}` : "";
      el.statRadio.textContent = `${c.host}:${c.port} · ${badgeText}${extraText} (${c.stream_id})`;
    } else if (status.running) {
      el.radioBadge.textContent = "正在握手...";
      el.statRadio.textContent = "正在连接 FlexRadio...";
    } else {
      el.radioBadge.textContent = "未连接电台";
      el.statRadio.textContent = "未运行";
    }

    el.statCurSlot.textContent = String(status.current_slot_count ?? 0);
    el.statLastSlot.textContent = String(status.last_slot_count ?? 0);
    el.statTotal.textContent = String(status.total_decodes ?? 0);
    el.statSlots.textContent = String(status.slots_completed ?? 0);
    el.activeCmd.textContent = status.active_cmd ? `命令: ${status.active_cmd}` : "";

    if (status.last_error && !status.running) {
      el.globalError.textContent = status.last_error;
      el.globalError.classList.remove("hidden");
    } else {
      el.globalError.classList.add("hidden");
    }

    const pskr = status.pskr;
    if (pskr && pskr.enabled) {
      el.btnPskrFlush.classList.remove("hidden");
      el.btnPskrFlush.disabled = (pskr.pending_count ?? 0) === 0;
      el.pskrBadge.className = pskr.last_error ? "badge badge-err" : "badge badge-ok";
      el.pskrBadge.textContent = `PSK: 待传 ${pskr.pending_count ?? 0} / 已传 ${pskr.uploaded_count ?? 0}`;
      el.pskrBadge.title = pskr.last_error
        ? pskr.last_error
        : pskr.last_upload_at
          ? `最近上传: ${pskr.last_upload_at} (${pskr.callsign} @ ${pskr.locator})`
          : `已启用 (${pskr.callsign} @ ${pskr.locator})`;
    } else {
      el.btnPskrFlush.classList.add("hidden");
      el.pskrBadge.className = "badge badge-muted";
      el.pskrBadge.textContent = "PSK: 未启用";
      el.pskrBadge.title = "可在配置页面开启 PSKReporter 上报";
    }

    syncQuickbar(status);
    renderMeter(status.meter);
  }

  function renderMeter(meter) {
    if (!el.meterSText) return;
    if (!meter || !meter.active || meter.dbm === null || meter.dbm === undefined) {
      el.meterSText.textContent = "--";
      el.meterSText.className = "meter-s-badge";
      el.meterDbmText.textContent = "-- dBm";
      el.meterBarFill.style.clipPath = "inset(0 100% 0 0)";
      el.meterBarPeak.classList.add("hidden");
      el.meterPeakText.textContent = "峰值 --";
      return;
    }

    const dbm = Number(meter.dbm);
    const pct = Math.max(0, Math.min(100, Number(meter.pct ?? 0)));
    const peakPct = Math.max(0, Math.min(100, Number(meter.peak_pct ?? pct)));

    let lvl = "lvl-low";
    if (dbm >= -73) lvl = "lvl-over";
    else if (dbm >= -85) lvl = "lvl-high";
    else if (dbm >= -103) lvl = "lvl-mid";

    el.meterSText.textContent = meter.s_text || "--";
    el.meterSText.className = `meter-s-badge ${lvl}`;
    el.meterDbmText.textContent = `${dbm.toFixed(1)} dBm`;
    el.meterBarFill.style.clipPath = `inset(0 ${(100 - pct).toFixed(1)}% 0 0)`;

    el.meterBarPeak.classList.remove("hidden");
    el.meterBarPeak.style.left = `${peakPct.toFixed(1)}%`;
    if (meter.peak_dbm !== null && meter.peak_dbm !== undefined) {
      el.meterPeakText.textContent = `峰值 ${Number(meter.peak_dbm).toFixed(1)} dBm`;
      el.meterPeakText.title = `近 2 秒峰值: ${meter.peak_s_text || ""} (${Number(meter.peak_dbm).toFixed(1)} dBm)`;
    } else {
      el.meterPeakText.textContent = "峰值 --";
    }
  }

  function formatDb(val) {
    const n = Number(val);
    if (!Number.isFinite(n)) return `${val} dB`;
    return n > 0 ? `+${n} dB` : `${n} dB`;
  }

  function syncQuickbar(status) {
    const conn = status?.connection;
    const rs = status?.radio_state;
    const freqUnlocked = Boolean(status?.freq_control_unlocked);

    el.btnFreqLock.classList.toggle("unlocked", freqUnlocked);
    el.btnFreqLock.classList.toggle("locked", !freqUnlocked);
    el.btnFreqLock.textContent = freqUnlocked ? "🔓 Web 控频中" : "🔒 跟随主程序";
    el.btnFreqLock.title = freqUnlocked
      ? "当前允许 Web 修改频率/波段/电台模式；点击恢复只读锁定"
      : "频率/波段/电台模式已锁定（仅跟随主程序）；点击可临时解锁";
    el.btnFreqLock.disabled = state.radioBusy;

    const freqDisabled = state.radioBusy || !freqUnlocked;
    const freqNum = conn?.slice_freq_mhz ? Number.parseFloat(conn.slice_freq_mhz) : NaN;
    el.bandBtns.forEach((btn) => {
      const bf = Number.parseFloat(btn.dataset.freq || "");
      const isMatch = Number.isFinite(freqNum) && Number.isFinite(bf) && Math.abs(freqNum - bf) < 0.002;
      btn.classList.toggle("active", isMatch);
      btn.disabled = freqDisabled;
    });

    if (Number.isFinite(freqNum) && document.activeElement !== el.quickFreqInput) {
      el.quickFreqInput.value = freqNum.toFixed(3);
    }
    el.quickFreqInput.disabled = freqDisabled;
    el.btnQuickTune.disabled = freqDisabled;

    const sliceMode = (conn?.slice_mode || "").trim().toUpperCase();
    if (
      sliceMode &&
      document.activeElement !== el.quickRadioMode &&
      Array.from(el.quickRadioMode.options).some((opt) => opt.value === sliceMode)
    ) {
      el.quickRadioMode.value = sliceMode;
    }
    el.quickRadioMode.disabled = freqDisabled;

    // RX antenna dropdown
    const rxantVal = (rs?.rxant || "").trim().toUpperCase();
    if (Array.isArray(rs?.ant_list) && rs.ant_list.length > 0) {
      const antOptions = [...rs.ant_list];
      if (rxantVal && !antOptions.includes(rxantVal)) {
        antOptions.push(rxantVal);
      }
      const listKey = antOptions.join(",");
      if (el.quickRxant.dataset.listKey !== listKey) {
        el.quickRxant.innerHTML = "";
        antOptions.forEach((ant) => {
          const opt = document.createElement("option");
          opt.value = ant;
          opt.textContent = ant;
          el.quickRxant.appendChild(opt);
        });
        el.quickRxant.dataset.listKey = listKey;
      }
    }
    if (
      rxantVal &&
      document.activeElement !== el.quickRxant &&
      Array.from(el.quickRxant.options).some((opt) => opt.value === rxantVal)
    ) {
      el.quickRxant.value = rxantVal;
    }

    // RF gain dropdown & step buttons
    const gainValues = rs?.rfgain_info?.values;
    if (Array.isArray(gainValues) && gainValues.length > 0) {
      const opts = gainValues.map((v) => Number(v)).filter((v) => Number.isFinite(v));
      if (rs?.rfgain !== null && rs?.rfgain !== undefined) {
        const cur = Number(rs.rfgain);
        if (Number.isFinite(cur) && !opts.includes(cur)) {
          opts.push(cur);
          opts.sort((a, b) => a - b);
        }
      }
      const listKey = opts.join(",");
      if (el.quickRfgain.dataset.listKey !== listKey) {
        el.quickRfgain.innerHTML = "";
        opts.forEach((v) => {
          const opt = document.createElement("option");
          opt.value = String(v);
          opt.textContent = formatDb(v);
          el.quickRfgain.appendChild(opt);
        });
        el.quickRfgain.dataset.listKey = listKey;
      }
    }
    if (rs?.rfgain !== null && rs?.rfgain !== undefined && document.activeElement !== el.quickRfgain) {
      const valStr = String(rs.rfgain);
      if (Array.from(el.quickRfgain.options).some((opt) => opt.value === valStr)) {
        el.quickRfgain.value = valStr;
      }
    }
    const gIdx = el.quickRfgain.selectedIndex;
    const gLen = el.quickRfgain.options.length;
    el.quickRxant.disabled = state.radioBusy;
    el.quickRfgain.disabled = state.radioBusy;
    el.btnRfgainDown.disabled = state.radioBusy || gIdx <= 0;
    el.btnRfgainUp.disabled = state.radioBusy || gIdx < 0 || gIdx >= gLen - 1;

    const activeProfile = status?.profile || state.config?.profile || "wsjtx";
    const activeHybridExp =
      typeof status?.hybrid_experiment === "boolean"
        ? status.hybrid_experiment
        : Boolean(state.config?.hybrid_experiment);

    if (document.activeElement !== el.quickProfile) {
      el.quickProfile.value = activeProfile;
    }
    const isHybrid = activeProfile === "hybrid";
    el.quickHybridExp.checked = isHybrid && activeHybridExp;
    el.quickHybridExp.disabled = !isHybrid;
    el.wrapQuickHybridExp.style.opacity = isHybrid ? "1" : "0.5";
  }

  function snrClass(snr) {
    if (snr >= 0) return "snr-strong";
    if (snr >= -10) return "snr-mid";
    if (snr >= -18) return "snr-weak";
    return "snr-deep";
  }

  function snrColor(snr) {
    if (snr >= 0) return "#4ade80";
    if (snr >= -10) return "#38bdf8";
    if (snr >= -18) return "#fbbf24";
    return "#f87171";
  }

  function getFilteredDecodes() {
    const kw = el.filterText.value.trim().toUpperCase();
    const onlyCq = el.filterCq.checked;
    return state.decodes.filter((row) => {
      if (onlyCq && !row.is_cq) return false;
      if (kw) {
        const hay = `${row.utc} ${row.msg} ${row.freq} ${row.tag} ${row.callsign || ""} ${row.country || ""} ${row.country_zh || ""} ${row.continent || ""}`.toUpperCase();
        if (!hay.includes(kw)) return false;
      }
      return true;
    });
  }

  function renderDecodesTable() {
    const filtered = getFilteredDecodes();
    el.filterCount.textContent = `${filtered.length} 条`;

    const MAX_VISIBLE = 500;
    const rows = filtered.length > MAX_VISIBLE ? filtered.slice(-MAX_VISIBLE) : filtered;
    const myCall = (state.config?.my_call || "").trim().toUpperCase();

    if (rows.length === 0) {
      el.decodeTbody.innerHTML =
        '<tr class="empty-row"><td colspan="7">暂无符合条件的解码记录，等待下一个 15 秒周期...</td></tr>';
      drawBandActivity();
      return;
    }

    const parts = [];
    let prevUtc = null;
    for (const row of rows) {
      if (prevUtc !== null && prevUtc !== row.utc) {
        parts.push(
          `<tr class="row-slot-divider"><td colspan="7">── 周期 ${escapeHtml(row.utc)} UTC ──</td></tr>`
        );
      }
      prevUtc = row.utc;

      const msgUpper = row.msg.toUpperCase();
      const hitsMyCall = myCall && msgUpper.includes(myCall);
      const rowCls = hitsMyCall ? "row-mycall" : row.is_cq ? "row-cq" : "";
      const dtStr = (row.dt >= 0 ? "+" : "") + row.dt.toFixed(1);
      const tagHtml = row.tag ? `<span class="tag-pill">${escapeHtml(row.tag)}</span>` : "";

      const countryLabel = row.country_zh || row.country || "";
      const contHtml = row.continent ? `<span class="cont-pill">${escapeHtml(row.continent)}</span>` : "";
      const countryTitle = row.country
        ? `${row.country}${row.continent ? ` · ${row.continent}` : ""}${row.cq_zone ? ` · CQ ${row.cq_zone}` : ""}${row.itu_zone ? ` · ITU ${row.itu_zone}` : ""}`
        : "";
      const countryHtml = countryLabel ? `${escapeHtml(countryLabel)}${contHtml}` : "";

      parts.push(
        `<tr class="${rowCls}">` +
          `<td class="col-utc">${escapeHtml(row.utc)}</td>` +
          `<td class="col-snr ${snrClass(row.snr)}">${row.snr}</td>` +
          `<td class="col-dt">${dtStr}</td>` +
          `<td class="col-freq">${row.freq}</td>` +
          `<td class="col-msg">${escapeHtml(row.msg)}</td>` +
          `<td class="col-country" title="${escapeHtml(countryTitle)}">${countryHtml}</td>` +
          `<td class="col-tag">${tagHtml}</td>` +
        `</tr>`
      );
    }

    el.decodeTbody.innerHTML = parts.join("");
    if (el.autoScroll.checked) {
      el.decodeScroll.scrollTop = el.decodeScroll.scrollHeight;
    }
    drawBandActivity();
  }

  function drawBandActivity() {
    const canvas = el.bandCanvas;
    if (!canvas) return;
    const width = canvas.clientWidth || 800;
    const height = canvas.height || 56;
    if (canvas.width !== width) {
      canvas.width = width;
    }
    const ctx = canvas.getContext("2d");
    ctx.clearRect(0, 0, width, height);

    // Background grid lines every 500 Hz (0..3000 Hz)
    const maxHz = 3000;
    ctx.strokeStyle = "rgba(142, 161, 189, 0.16)";
    ctx.fillStyle = "#8ea1bd";
    ctx.font = "10px monospace";
    ctx.lineWidth = 1;

    for (let hz = 500; hz < maxHz; hz += 500) {
      const x = Math.round((hz / maxHz) * width) + 0.5;
      ctx.beginPath();
      ctx.moveTo(x, 0);
      ctx.lineTo(x, height - 14);
      ctx.stroke();
      ctx.fillText(`${hz}`, x + 3, height - 3);
    }
    ctx.fillText("0 Hz", 4, height - 3);
    ctx.fillText("3000", width - 30, height - 3);

    if (state.decodes.length === 0) {
      el.bandHint.textContent = "暂无频谱活动";
      return;
    }

    const latestUtc = state.decodes[state.decodes.length - 1].utc;
    const active = state.decodes.filter((d) => d.utc === latestUtc);
    el.bandHint.textContent = `周期 ${latestUtc} UTC · ${active.length} 个活跃信号`;

    for (const d of active) {
      if (d.freq < 0 || d.freq > maxHz) continue;
      const x = (d.freq / maxHz) * width;
      const norm = Math.max(0.15, Math.min(1, (d.snr + 26) / 36));
      const barH = Math.round(norm * (height - 20));
      ctx.fillStyle = snrColor(d.snr);
      ctx.fillRect(Math.round(x) - 2, height - 16 - barH, 4, barH);
    }
  }

  window.addEventListener("resize", drawBandActivity);

  function renderLogs() {
    el.logCount.textContent = `${state.logs.length} 条`;
    el.logPre.textContent = state.logs
      .map((l) => `[${l.ts}] [${l.level}] ${l.message}`)
      .join("\n");
    el.logPre.scrollTop = el.logPre.scrollHeight;
  }

  // Config form management
  function syncFormVisibility() {
    const mode = el.configForm.elements["mode"].value;
    const isStandalone = mode === "standalone";
    el.fieldStation.classList.toggle("hidden", isStandalone);
    el.fieldFreq.classList.toggle("hidden", !isStandalone);
    el.fieldAnt.classList.toggle("hidden", !isStandalone);

    const isHybrid = el.cfgProfile.value === "hybrid";
    el.cfgHybridExp.disabled = !isHybrid;
    if (!isHybrid) {
      el.cfgHybridExp.checked = false;
    }
    el.wrapHybridExp.style.opacity = isHybrid ? "1" : "0.5";
  }

  function populateConfigForm(cfg) {
    if (!cfg) return;
    state.config = cfg;
    const f = el.configForm.elements;
    f["mode"].value = cfg.mode || "multiflex";
    f["host"].value = cfg.host || "";
    f["port"].value = cfg.port ?? 4992;
    f["dax_channel"].value = String(cfg.dax_channel ?? 1);
    f["station"].value = cfg.station || "";
    f["freq_mhz"].value = cfg.freq_mhz || "";
    f["ant"].value = cfg.ant || "ANT1";
    f["channel"].value = cfg.channel || "mono";
    f["udp_bind"].value = cfg.udp_bind || "0.0.0.0:0";
    f["auto_start"].checked = Boolean(cfg.auto_start);

    f["profile"].value = cfg.profile || "wsjtx";
    f["rx_frequency"].value = cfg.rx_frequency || "";
    f["my_call"].value = cfg.my_call || "";
    f["my_grid"].value = cfg.my_grid || "";
    f["his_call"].value = cfg.his_call || "";
    f["his_grid"].value = cfg.his_grid || "";
    f["low"].value = cfg.low || "";
    f["high"].value = cfg.high || "";
    f["jtdx_threads"].value = cfg.jtdx_threads || "";
    f["swl"].checked = Boolean(cfg.swl);
    f["nagain"].checked = Boolean(cfg.nagain);
    f["hybrid_experiment"].checked = Boolean(cfg.hybrid_experiment);

    f["udp"].checked = Boolean(cfg.udp);
    f["udp_host"].value = cfg.udp_host || "127.0.0.1";
    f["udp_port"].value = cfg.udp_port ?? 2238;

    f["pskr_enabled"].checked = Boolean(cfg.pskr_enabled);
    f["pskr_callsign"].value = cfg.pskr_callsign || "";
    f["pskr_locator"].value = cfg.pskr_locator || "";
    f["pskr_antenna"].value = cfg.pskr_antenna || "";
    f["pskr_interval_sec"].value = cfg.pskr_interval_sec ?? 300;
    f["pskr_host"].value = cfg.pskr_host || "report.pskreporter.info";
    f["pskr_port"].value = cfg.pskr_port ?? 4739;
    f["pskr_fallback_freq_mhz"].value = cfg.pskr_fallback_freq_mhz || "";

    el.configError.classList.add("hidden");
    syncFormVisibility();
    syncQuickbar(state.status);
  }

  function readConfigForm() {
    const f = el.configForm.elements;
    return {
      auto_start: f["auto_start"].checked,
      mode: f["mode"].value,
      host: f["host"].value.trim(),
      port: Number(f["port"].value || 4992),
      dax_channel: Number(f["dax_channel"].value || 1),
      station: f["station"].value.trim(),
      freq_mhz: f["freq_mhz"].value.trim(),
      ant: f["ant"].value.trim() || "ANT1",
      channel: f["channel"].value,
      udp_bind: f["udp_bind"].value.trim() || "0.0.0.0:0",
      profile: f["profile"].value,
      my_call: f["my_call"].value.trim(),
      my_grid: f["my_grid"].value.trim(),
      his_call: f["his_call"].value.trim(),
      his_grid: f["his_grid"].value.trim(),
      low: f["low"].value.trim(),
      high: f["high"].value.trim(),
      rx_frequency: f["rx_frequency"].value.trim(),
      swl: f["swl"].checked,
      nagain: f["nagain"].checked,
      jtdx_threads: f["jtdx_threads"].value.trim(),
      hybrid_experiment: f["hybrid_experiment"].checked,
      udp: f["udp"].checked,
      udp_host: f["udp_host"].value.trim() || "127.0.0.1",
      udp_port: Number(f["udp_port"].value || 2238),
      pskr_enabled: f["pskr_enabled"].checked,
      pskr_callsign: f["pskr_callsign"].value.trim(),
      pskr_locator: f["pskr_locator"].value.trim(),
      pskr_antenna: f["pskr_antenna"].value.trim(),
      pskr_interval_sec: Number(f["pskr_interval_sec"].value || 300),
      pskr_host: f["pskr_host"].value.trim() || "report.pskreporter.info",
      pskr_port: Number(f["pskr_port"].value || 4739),
      pskr_fallback_freq_mhz: f["pskr_fallback_freq_mhz"].value.trim(),
    };
  }

  el.configForm.querySelectorAll('input[name="mode"]').forEach((r) => {
    r.addEventListener("change", syncFormVisibility);
  });
  el.cfgProfile.addEventListener("change", syncFormVisibility);

  async function saveConfig(applyNow) {
    el.configError.classList.add("hidden");
    const payload = { config: readConfigForm(), apply: applyNow };
    try {
      const res = await fetch("/api/config", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const data = await res.json();
      if (!res.ok) {
        el.configError.textContent = data.error || "保存失败";
        el.configError.classList.remove("hidden");
        toast(data.error || "保存配置失败", "err");
        return;
      }
      populateConfigForm(data.config);
      if (data.status) renderStatus(data.status);
      renderDecodesTable();
      toast(applyNow ? "配置已保存并重启解码" : "配置已保存");
    } catch (err) {
      el.configError.textContent = `请求失败: ${err.message}`;
      el.configError.classList.remove("hidden");
    }
  }

  el.configForm.addEventListener("submit", (e) => {
    e.preventDefault();
    saveConfig(true);
  });
  el.btnSaveOnly.addEventListener("click", () => saveConfig(false));
  el.btnResetForm.addEventListener("click", () => {
    populateConfigForm(state.config);
    toast("已还原为当前生效配置");
  });

  // FlexRadio discovery
  el.btnDiscover.addEventListener("click", async () => {
    const host = el.discoverHost.value.trim();
    const qs = host ? `?host=${encodeURIComponent(host)}` : "";
    el.btnDiscover.disabled = true;
    el.btnDiscover.textContent = "扫描中...";
    el.discoverResults.innerHTML = '<div class="discover-empty">正在扫描局域网 FlexRadio 设备...</div>';
    try {
      const res = await fetch(`/api/discover${qs}`);
      const data = await res.json();
      if (!res.ok) {
        el.discoverResults.innerHTML = `<div class="alert alert-error">${escapeHtml(data.error || "扫描失败")}</div>`;
        return;
      }
      renderDiscoveryResults(data.radios || []);
    } catch (err) {
      el.discoverResults.innerHTML = `<div class="alert alert-error">扫描失败: ${escapeHtml(err.message)}</div>`;
    } finally {
      el.btnDiscover.disabled = false;
      el.btnDiscover.textContent = "扫描电台";
    }
  });

  function renderDiscoveryResults(radios) {
    if (!radios.length) {
      el.discoverResults.innerHTML =
        '<div class="discover-empty">未在 UDP 4992 发现 FlexRadio。请确认电台在同一局域网，或手动输入电台 IP 扫描。</div>';
      return;
    }

    el.discoverResults.innerHTML = "";
    radios.forEach((radio) => {
      const card = document.createElement("div");
      card.className = "radio-item";

      const stationsMap = new Map();
      (radio.stations || []).forEach((s) => stationsMap.set(s.handle.toUpperCase(), s.station));

      const head = document.createElement("div");
      head.className = "radio-item-head";
      head.innerHTML =
        `<div><strong>${escapeHtml(radio.model)} ${radio.nickname ? `'${escapeHtml(radio.nickname)}'` : ""}</strong> ` +
        `<span class="radio-meta">${escapeHtml(radio.callsign || "")} · ${escapeHtml(radio.ip)}:${radio.port} · ${escapeHtml(radio.version || "")}</span></div>`;

      const useRadioBtn = document.createElement("button");
      useRadioBtn.type = "button";
      useRadioBtn.className = "btn btn-sm btn-primary";
      useRadioBtn.textContent = "使用此电台 IP";
      useRadioBtn.addEventListener("click", () => {
        el.configForm.elements["host"].value = radio.ip;
        el.configForm.elements["port"].value = radio.port || 4992;
        toast(`已填入电台 ${radio.ip}:${radio.port}`);
      });
      head.appendChild(useRadioBtn);
      card.appendChild(head);

      const list = document.createElement("div");
      list.className = "slice-list";

      if (!radio.slices || radio.slices.length === 0) {
        const empty = document.createElement("div");
        empty.className = "discover-empty";
        empty.textContent =
          radio.stations && radio.stations.length
            ? `在线站点: ${radio.stations.map((s) => s.station).join(", ")}（暂无活动 Slice）`
            : "暂无在线 SmartSDR GUI 站点（可使用独立无头模式并填写 --freq）";
        list.appendChild(empty);
      } else {
        radio.slices.forEach((sl) => {
          const stName = stationsMap.get((sl.owner || "").toUpperCase()) || "";
          const row = document.createElement("div");
          row.className = "slice-row";
          row.innerHTML =
            `<span>Slice ${escapeHtml(sl.letter || String(sl.index))} · ${escapeHtml(sl.freq_mhz)} MHz · ${escapeHtml(sl.mode)} · DAX ${sl.dax}` +
            `${stName ? ` · 站点 '${escapeHtml(stName)}'` : ""}</span>`;

          const fillBtn = document.createElement("button");
          fillBtn.type = "button";
          fillBtn.className = "btn btn-sm btn-ghost";
          fillBtn.textContent = "填入配置";
          fillBtn.addEventListener("click", () => {
            el.configForm.elements["mode"].value = "multiflex";
            el.configForm.elements["host"].value = radio.ip;
            el.configForm.elements["port"].value = radio.port || 4992;
            if (sl.dax >= 1 && sl.dax <= 8) {
              el.configForm.elements["dax_channel"].value = String(sl.dax);
            }
            if (stName) {
              el.configForm.elements["station"].value = stName;
            }
            syncFormVisibility();
            toast(`已填入 Slice ${sl.letter} (${sl.freq_mhz} MHz / DAX ${sl.dax})`);
          });
          row.appendChild(fillBtn);
          list.appendChild(row);
        });
      }

      card.appendChild(list);
      el.discoverResults.appendChild(card);
    });
  }

  // Control buttons
  async function sendControl(action) {
    try {
      const res = await fetch("/api/control", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action }),
      });
      const data = await res.json();
      if (!res.ok) {
        toast(data.error || "操作失败", "err");
        return;
      }
      if (data.status) renderStatus(data.status);
    } catch (err) {
      toast(`请求失败: ${err.message}`, "err");
    }
  }

  el.btnStart.addEventListener("click", () => sendControl("start"));
  el.btnStop.addEventListener("click", () => sendControl("stop"));
  el.btnRestart.addEventListener("click", () => sendControl("restart"));

  function setRadioControlsDisabled(disabled) {
    state.radioBusy = disabled;
    el.btnFreqLock.disabled = disabled;
    el.bandBtns.forEach((b) => {
      b.disabled = disabled;
    });
    el.quickFreqInput.disabled = disabled;
    el.btnQuickTune.disabled = disabled;
    el.quickRadioMode.disabled = disabled;
    el.quickRxant.disabled = disabled;
    el.quickRfgain.disabled = disabled;
    el.btnRfgainDown.disabled = disabled;
    el.btnRfgainUp.disabled = disabled;
    if (!disabled) {
      syncQuickbar(state.status);
    }
  }

  async function toggleFreqControlLock() {
    const nextUnlocked = !Boolean(state.status?.freq_control_unlocked);
    el.btnFreqLock.disabled = true;
    try {
      const res = await fetch("/api/radio/lock", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ unlocked: nextUnlocked }),
      });
      const data = await res.json();
      if (!res.ok) {
        toast(data.error || "切换控频锁状态失败", "err");
        return;
      }
      if (data.status) renderStatus(data.status);
      toast(
        data.freq_control_unlocked
          ? "已解锁 Web 频率/波段/模式控制（注意勿与主程序同时改频）"
          : "已恢复只读锁定，频率仅跟随主程序"
      );
    } catch (err) {
      toast(`切换控频锁状态失败: ${err.message}`, "err");
    } finally {
      el.btnFreqLock.disabled = false;
      syncQuickbar(state.status);
    }
  }

  async function tuneRadio(freqMhz, mode = null) {
    if (!state.status?.freq_control_unlocked) {
      toast("频率与电台模式已锁定（仅跟随主程序），如需控制请先点击顶部解锁", "err");
      return;
    }
    const num = Number.parseFloat(String(freqMhz).trim());
    if (!Number.isFinite(num) || num < 0.03 || num > 60) {
      toast("请输入有效频率 (0.03 – 60 MHz)", "err");
      return;
    }
    setRadioControlsDisabled(true);
    try {
      const payload = { freq_mhz: num };
      if (mode) payload.mode = mode;
      const res = await fetch("/api/radio/tune", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      const data = await res.json();
      if (!res.ok) {
        toast(data.error || "切换频率失败", "err");
        return;
      }
      if (data.status) renderStatus(data.status);
      toast(`已切换到 ${Number(data.result?.freq_mhz ?? num).toFixed(3)} MHz`);
    } catch (err) {
      toast(`切换频率失败: ${err.message}`, "err");
    } finally {
      setRadioControlsDisabled(false);
    }
  }

  async function switchRadioMode(mode) {
    const prevMode = state.status?.connection?.slice_mode || "DIGU";
    if (!state.status?.freq_control_unlocked) {
      el.quickRadioMode.value = prevMode;
      toast("频率与电台模式已锁定（仅跟随主程序），如需控制请先点击顶部解锁", "err");
      return;
    }
    setRadioControlsDisabled(true);
    try {
      const res = await fetch("/api/radio/mode", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ mode }),
      });
      const data = await res.json();
      if (!res.ok) {
        toast(data.error || "切换电台模式失败", "err");
        el.quickRadioMode.value = prevMode;
        return;
      }
      if (data.status) renderStatus(data.status);
      toast(`电台模式已切换为 ${data.result?.mode || mode}`);
    } catch (err) {
      toast(`切换电台模式失败: ${err.message}`, "err");
      el.quickRadioMode.value = prevMode;
    } finally {
      setRadioControlsDisabled(false);
    }
  }

  async function switchRadioAntenna(rxant) {
    const prevAnt = state.status?.radio_state?.rxant || "";
    setRadioControlsDisabled(true);
    try {
      const res = await fetch("/api/radio/antenna", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ rxant }),
      });
      const data = await res.json();
      if (!res.ok) {
        toast(data.error || "切换接收天线失败", "err");
        if (prevAnt) el.quickRxant.value = prevAnt;
        return;
      }
      if (data.status) renderStatus(data.status);
      toast(`接收天线已切换为 ${data.result?.rxant || rxant}`);
    } catch (err) {
      toast(`切换接收天线失败: ${err.message}`, "err");
      if (prevAnt) el.quickRxant.value = prevAnt;
    } finally {
      setRadioControlsDisabled(false);
    }
  }

  async function switchRadioRfgain(rfgain) {
    const prevGain = state.status?.radio_state?.rfgain;
    const gainNum = Number.parseInt(String(rfgain), 10);
    if (!Number.isFinite(gainNum)) {
      toast("无效的 RF 增益值", "err");
      if (prevGain !== null && prevGain !== undefined) {
        el.quickRfgain.value = String(prevGain);
      }
      return;
    }
    setRadioControlsDisabled(true);
    try {
      const res = await fetch("/api/radio/rfgain", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ rfgain: gainNum }),
      });
      const data = await res.json();
      if (!res.ok) {
        toast(data.error || "切换 RF 增益失败", "err");
        if (prevGain !== null && prevGain !== undefined) {
          el.quickRfgain.value = String(prevGain);
        }
        return;
      }
      if (data.status) renderStatus(data.status);
      toast(`RF 增益已切换为 ${formatDb(data.result?.rfgain ?? gainNum)}`);
    } catch (err) {
      toast(`切换 RF 增益失败: ${err.message}`, "err");
      if (prevGain !== null && prevGain !== undefined) {
        el.quickRfgain.value = String(prevGain);
      }
    } finally {
      setRadioControlsDisabled(false);
    }
  }

  async function switchDecodeProfile(profile, hybridExperiment) {
    const baseCfg = state.config ? { ...state.config } : readConfigForm();
    if (profile === "dx" && !String(baseCfg.his_call || "").trim()) {
      syncQuickbar(state.status);
      toast("dx 定向模式需要填写对方呼号 (his_call)，请先在配置页填写", "err");
      document.querySelector('.tab[data-tab="config"]')?.click();
      el.configForm.elements["his_call"]?.focus();
      return;
    }

    const nextCfg = {
      ...baseCfg,
      profile,
      hybrid_experiment: profile === "hybrid" ? Boolean(hybridExperiment) : false,
    };

    el.quickProfile.disabled = true;
    el.quickHybridExp.disabled = true;
    try {
      const res = await fetch("/api/config", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ apply: true, config: nextCfg }),
      });
      const data = await res.json();
      if (!res.ok) {
        toast(data.error || "切换解码 Profile 失败", "err");
        syncQuickbar(state.status);
        return;
      }
      if (data.config) populateConfigForm(data.config);
      if (data.status) renderStatus(data.status);
      const expText = nextCfg.hybrid_experiment ? " + 实验增强" : "";
      toast(`解码模式已切换为 ${profile}${expText}，正在重启解码进程`);
    } catch (err) {
      toast(`切换解码 Profile 失败: ${err.message}`, "err");
      syncQuickbar(state.status);
    } finally {
      el.quickProfile.disabled = false;
      syncQuickbar(state.status);
    }
  }

  el.btnFreqLock.addEventListener("click", toggleFreqControlLock);

  el.bandBtns.forEach((btn) => {
    btn.addEventListener("click", () => tuneRadio(btn.dataset.freq));
  });

  el.btnQuickTune.addEventListener("click", () => {
    tuneRadio(el.quickFreqInput.value);
  });

  el.quickFreqInput.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") {
      ev.preventDefault();
      tuneRadio(el.quickFreqInput.value);
    }
  });

  el.quickRadioMode.addEventListener("change", () => {
    switchRadioMode(el.quickRadioMode.value);
  });

  el.quickRxant.addEventListener("change", () => {
    switchRadioAntenna(el.quickRxant.value);
  });

  el.quickRfgain.addEventListener("change", () => {
    switchRadioRfgain(el.quickRfgain.value);
  });

  el.btnRfgainDown.addEventListener("click", () => {
    const idx = el.quickRfgain.selectedIndex;
    if (idx > 0) {
      const targetVal = Number.parseInt(el.quickRfgain.options[idx - 1].value, 10);
      switchRadioRfgain(targetVal);
    }
  });

  el.btnRfgainUp.addEventListener("click", () => {
    const idx = el.quickRfgain.selectedIndex;
    if (idx >= 0 && idx < el.quickRfgain.options.length - 1) {
      const targetVal = Number.parseInt(el.quickRfgain.options[idx + 1].value, 10);
      switchRadioRfgain(targetVal);
    }
  });

  el.quickProfile.addEventListener("change", () => {
    const nextProfile = el.quickProfile.value;
    const nextExp = nextProfile === "hybrid" ? el.quickHybridExp.checked : false;
    switchDecodeProfile(nextProfile, nextExp);
  });

  el.quickHybridExp.addEventListener("change", () => {
    if (el.quickProfile.value === "hybrid") {
      switchDecodeProfile("hybrid", el.quickHybridExp.checked);
    }
  });

  el.btnPskrFlush.addEventListener("click", async () => {
    el.btnPskrFlush.disabled = true;
    try {
      const res = await fetch("/api/pskr/flush", { method: "POST" });
      const data = await res.json();
      if (data.status) renderStatus(data.status);
      toast(data.message || (res.ok ? "上传完成" : "上传失败"), res.ok ? "ok" : "err");
    } catch (err) {
      toast(`请求失败: ${err.message}`, "err");
    } finally {
      if (state.status?.pskr) {
        el.btnPskrFlush.disabled = (state.status.pskr.pending_count ?? 0) === 0;
      }
    }
  });

  el.btnClear.addEventListener("click", async () => {
    await fetch("/api/clear", { method: "POST" });
  });

  el.btnExport.addEventListener("click", () => {
    const rows = getFilteredDecodes();
    const lines = rows.map((r) => {
      const dt = (r.dt >= 0 ? "+" : "") + r.dt.toFixed(1);
      const tag = r.tag ? ` ${r.tag}` : "";
      const ctry = r.country_zh || r.country
        ? `  [${r.country_zh && r.country && r.country_zh !== r.country ? `${r.country_zh} / ${r.country}` : (r.country_zh || r.country)}]`
        : "";
      return `${r.utc} ${String(r.snr).padStart(3)} ${dt.padStart(5)} ${String(r.freq).padStart(5)} ${r.msg}${tag}${ctry}`;
    });
    const blob = new Blob([lines.join("\n") + "\n"], { type: "text/plain;charset=utf-8" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `ft8rs-decodes-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, "-")}.txt`;
    a.click();
    URL.revokeObjectURL(url);
  });

  el.filterText.addEventListener("input", renderDecodesTable);
  el.filterCq.addEventListener("change", renderDecodesTable);

  // SSE stream
  function connectSSE() {
    if (state.eventsSource) {
      state.eventsSource.close();
    }
    const es = new EventSource("/api/events");
    state.eventsSource = es;

    es.addEventListener("snapshot", (ev) => {
      const data = JSON.parse(ev.data);
      state.decodes = data.decodes || [];
      state.slots = data.slots || [];
      state.logs = data.logs || [];
      populateConfigForm(data.config);
      renderStatus(data.status);
      renderDecodesTable();
      renderLogs();
    });

    es.addEventListener("decode", (ev) => {
      const row = JSON.parse(ev.data);
      state.decodes.push(row);
      if (state.decodes.length > 2000) {
        state.decodes.splice(0, state.decodes.length - 2000);
      }
      renderDecodesTable();
    });

    es.addEventListener("slot_done", (ev) => {
      const slot = JSON.parse(ev.data);
      state.slots.push(slot);
      if (state.slots.length > 200) {
        state.slots.shift();
      }
      drawBandActivity();
    });

    es.addEventListener("status", (ev) => {
      renderStatus(JSON.parse(ev.data));
    });

    es.addEventListener("meter", (ev) => {
      renderMeter(JSON.parse(ev.data));
    });

    es.addEventListener("log", (ev) => {
      state.logs.push(JSON.parse(ev.data));
      if (state.logs.length > 200) {
        state.logs.shift();
      }
      renderLogs();
    });

    es.addEventListener("clear", () => {
      state.decodes = [];
      state.slots = [];
      renderDecodesTable();
    });

    es.onerror = () => {
      el.statusBadge.className = "badge badge-warn";
      el.statusBadge.textContent = "SSE 重连中...";
    };
  }

  connectSSE();
})();
