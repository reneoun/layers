// layers: small progressive enhancements. Everything works without this file.
(function () {
  "use strict";

  // Ask before destructive form submits.
  document.addEventListener("submit", function (ev) {
    var form = ev.target;
    var msg = form.getAttribute("data-confirm");
    if (msg && !window.confirm(msg)) ev.preventDefault();
  });

  // Value inputs are disabled while their mode is NULL or DEFAULT.
  function syncMode(sel) {
    var input = document.getElementById(sel.getAttribute("data-mode-for"));
    if (input) input.disabled = sel.value !== "value";
  }
  document.querySelectorAll("select[data-mode-for]").forEach(function (sel) {
    syncMode(sel);
    sel.addEventListener("change", function () {
      syncMode(sel);
      if (sel.value === "value") {
        var input = document.getElementById(sel.getAttribute("data-mode-for"));
        if (input) input.focus();
      }
    });
  });

  // Ctrl+Enter / Cmd+Enter runs the SQL console.
  var sql = document.getElementById("sql");
  if (sql) {
    sql.addEventListener("keydown", function (ev) {
      if (ev.key === "Enter" && (ev.ctrlKey || ev.metaKey)) {
        ev.preventDefault();
        if (sql.form.requestSubmit) sql.form.requestSubmit();
        else sql.form.submit();
      }
    });
  }

  // Filter table lists as you type.
  document.querySelectorAll("input[data-filter]").forEach(function (box) {
    var table = document.getElementById(box.getAttribute("data-filter"));
    if (!table) return;
    box.addEventListener("input", function () {
      var q = box.value.toLowerCase();
      table.querySelectorAll("tbody tr").forEach(function (tr) {
        var name = tr.cells[0] ? tr.cells[0].textContent.toLowerCase() : "";
        tr.hidden = q !== "" && name.indexOf(q) === -1;
      });
    });
  });
})();
