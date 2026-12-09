import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import {fileURLToPath} from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const viewer = fs.readFileSync(
  path.join(root, "packages", "ss-ai-test-audit", "src", "viewer.html"),
  "utf8"
);
const script = viewer.match(/<script>\s*([\s\S]*?)\s*<\/script>\s*<\/body>/)[1];

/// Loads named declarations from the checked-in viewer and supplies only their runtime collaborators.
function loadFunctions(names, values) {
  const declarations = names.map(extractFunction).join("\n");
  const keys = Object.keys(values);
  return Function(
    ...keys,
    `${declarations}\nreturn {${names.join(",")}};`
  )(...keys.map(key => values[key]));
}

/// Extracts one JavaScript declaration while ignoring braces inside ordinary literals and comments.
function extractFunction(name) {
  const start = script.indexOf(`function ${name}(`);
  assert.notEqual(start, -1, `Missing viewer function ${name}`);
  const bodyStart = script.indexOf("{", start);
  let depth = 0;
  let state = "code";
  for (let offset = bodyStart; offset < script.length; offset += 1) {
    const character = script[offset];
    const next = script[offset + 1];
    if (state === "single" || state === "double" || state === "template" || state === "regex") {
      if (character === "\\") {
        offset += 1;
      } else if (
        (state === "single" && character === "'") ||
        (state === "double" && character === "\"") ||
        (state === "template" && character === "`") ||
        (state === "regex" && character === "/")
      ) {
        state = "code";
      }
      continue;
    }
    if (state === "line-comment") {
      if (character === "\n") {
        state = "code";
      }
      continue;
    }
    if (state === "block-comment") {
      if (character === "*" && next === "/") {
        state = "code";
        offset += 1;
      }
      continue;
    }
    if (character === "'") {
      state = "single";
    } else if (character === "\"") {
      state = "double";
    } else if (character === "`") {
      state = "template";
    } else if (character === "/" && next === "/") {
      state = "line-comment";
      offset += 1;
    } else if (character === "/" && next === "*") {
      state = "block-comment";
      offset += 1;
    } else if (character === "/") {
      state = "regex";
    } else if (character === "{") {
      depth += 1;
    } else if (character === "}" && --depth === 0) {
      return script.slice(start, offset + 1);
    }
  }
  throw new Error(`Unterminated viewer function ${name}`);
}

{
  const testsByPath = new Map([
    ["src/lib.rs", [{id: "T0001", line: "15"}]],
    ["src/tie.rs", [{id: "T0002", line: "7"}]]
  ]);
  const assertionsByPath = new Map([
    ["src/lib.rs", [
      {assertion: {id: "A0001", line: "8"}},
      {assertion: {id: "A0002", line: "3"}, hidden: true},
      {assertion: {id: "A0003", line: "0"}}
    ]],
    ["src/tie.rs", [
      {assertion: {id: "A0004", line: "7"}}
    ]]
  ]);
  const {firstRenderedMarker} = loadFunctions(
    ["firstRenderedMarker"],
    {
      testsByPath,
      assertionsByPath,
      filters: () => ({}),
      assertionMatches: row => !row.hidden
    }
  );
  assert.deepEqual(
    firstRenderedMarker("src/lib.rs"),
    {kind: "assertion", id: "A0001", line: 8}
  );
  assert.deepEqual(
    firstRenderedMarker("src/tie.rs"),
    {kind: "test", id: "T0002", line: 7}
  );
  assert.equal(firstRenderedMarker("missing.rs"), null);
}

{
  const captured = new Set();
  const attributes = new Map();
  const listeners = new Map();
  const windowListeners = new Map();
  const styleWrites = [];
  const splitter = {
    addEventListener(name, listener) {
      listeners.set(name, listener);
    },
    setPointerCapture(id) {
      captured.add(id);
    },
    hasPointerCapture(id) {
      return captured.has(id);
    },
    releasePointerCapture(id) {
      captured.delete(id);
    },
    setAttribute(name, value) {
      attributes.set(name, value);
    },
    getAttribute(name) {
      return attributes.get(name) || "tree-pane";
    }
  };
  const workspace = {
    clientWidth: 1000,
    style: {
      setProperty(name, value) {
        styleWrites.push([name, value]);
        controlledWidth = Number.parseInt(value, 10);
      }
    }
  };
  let controlledWidth = 300;
  const controlled = {
    getBoundingClientRect: () => ({width: controlledWidth})
  };
  const otherPane = {getBoundingClientRect: () => ({width: 400})};
  const splitters = [
    {getBoundingClientRect: () => ({width: 6})},
    {getBoundingClientRect: () => ({width: 6})}
  ];
  const {bindSplitter} = loadFunctions(
    ["bindSplitter"],
    {
      document: {
        querySelector: () => workspace,
        querySelectorAll: () => splitters
      },
      window: {
        addEventListener(name, listener) {
          windowListeners.set(name, listener);
        }
      }
    }
  );
  let sync;
  sync = bindSplitter(
    splitter,
    controlled,
    otherPane,
    400,
    "--left-pane",
    224,
    640,
    value => value,
    1,
    () => sync()
  );
  assert.equal(attributes.get("aria-valuenow"), "300");
  assert.equal(attributes.get("aria-valuemax"), "368");
  assert.equal(windowListeners.has("resize"), false);
  listeners.get("pointerdown")({pointerId: 1, clientX: 400, preventDefault() {}});
  assert.deepEqual(styleWrites, []);
  listeners.get("pointermove")({pointerId: 1, clientX: 401});
  assert.deepEqual(styleWrites, [["--left-pane", "368px"]]);
  assert.equal(attributes.get("aria-valuenow"), "368");
  assert.equal(attributes.get("aria-valuemax"), "368");
  let prevented = false;
  listeners.get("keydown")({
    key: "ArrowLeft",
    shiftKey: false,
    preventDefault() {
      prevented = true;
    }
  });
  assert.deepEqual(styleWrites.at(-1), ["--left-pane", "358px"]);
  assert.equal(attributes.get("aria-valuenow"), "358");
  assert.equal(prevented, true);
  controlledWidth = 590;
  listeners.get("keydown")({
    key: "ArrowRight",
    shiftKey: false,
    preventDefault() {}
  });
  assert.deepEqual(styleWrites.at(-1), ["--left-pane", "368px"]);
  assert.equal(attributes.get("aria-valuenow"), "368");
  workspace.clientWidth = 1200;
  controlledWidth = 300;
  sync();
  assert.equal(attributes.get("aria-valuenow"), "300");
  assert.equal(attributes.get("aria-valuemax"), "568");
}

{
  const makeSplitter = () => {
    const attributes = new Map();
    const listeners = new Map();
    const captured = new Set();
    return {
      attributes,
      listeners,
      splitter: {
        addEventListener(name, listener) {
          listeners.set(name, listener);
        },
        setPointerCapture(id) {
          captured.add(id);
        },
        hasPointerCapture(id) {
          return captured.has(id);
        },
        releasePointerCapture(id) {
          captured.delete(id);
        },
        setAttribute(name, value) {
          attributes.set(name, value);
        },
        getBoundingClientRect: () => ({width: 6})
      }
    };
  };
  const left = makeSplitter();
  const right = makeSplitter();
  const paneWidths = {
    "tree-pane": 300,
    "detail-pane": 400
  };
  const panes = Object.fromEntries(
    Object.keys(paneWidths).map(id => [
      id,
      {getBoundingClientRect: () => ({width: paneWidths[id]})}
    ])
  );
  const workspace = {
    clientWidth: 1000,
    style: {
      setProperty(name, value) {
        paneWidths[
          name === "--left-pane" ? "tree-pane" : "detail-pane"
        ] = Number.parseInt(value, 10);
      }
    }
  };
  const elements = {
    "tree-pane": panes["tree-pane"],
    "detail-pane": panes["detail-pane"],
    "left-splitter": left.splitter,
    "right-splitter": right.splitter
  };
  const windowListeners = new Map();
  const {bindSplitters} = loadFunctions(
    ["bindSplitters", "bindSplitter"],
    {
      document: {
        getElementById: id => elements[id],
        querySelector: () => workspace,
        querySelectorAll: () => [left.splitter, right.splitter]
      },
      window: {
        innerWidth: 1000,
        addEventListener(name, listener) {
          windowListeners.set(name, listener);
        }
      }
    }
  );

  bindSplitters();
  assert.equal(right.attributes.get("aria-valuemax"), "468");
  left.listeners.get("pointerdown")({
    pointerId: 1,
    preventDefault() {}
  });
  left.listeners.get("pointermove")({pointerId: 1, clientX: 368});
  assert.equal(left.attributes.get("aria-valuenow"), "368");
  assert.equal(right.attributes.get("aria-valuemax"), "400");
  assert.equal(windowListeners.has("resize"), true);
  workspace.clientWidth = 1200;
  paneWidths["tree-pane"] = 350;
  paneWidths["detail-pane"] = 420;
  windowListeners.get("resize")();
  assert.equal(left.attributes.get("aria-valuenow"), "350");
  assert.equal(left.attributes.get("aria-valuemax"), "548");
  assert.equal(right.attributes.get("aria-valuenow"), "420");
  assert.equal(right.attributes.get("aria-valuemax"), "618");
  right.listeners.get("keydown")({
    key: "ArrowRight",
    shiftKey: false,
    preventDefault() {}
  });
  assert.equal(right.attributes.get("aria-valuenow"), "410");
  assert.equal(left.attributes.get("aria-valuemax"), "558");
}

{
  const draftValues = new Map([
    ["group:A000001,A000002,A000003,A000004", "  Shared group answer\n    nested"],
    ["A000003", " Site override "],
    ["A000005", " Site-only answer "]
  ]);
  const assertion = (id, path, line, endLine) => ({
    assertion: {id, path, line, endLine},
    classification: {reviewReason: `Request for ${id}`}
  });
  const sharedRequest = assertion("A000001", "src/first.rs", 10, 10);
  const repeatedRequest = assertion("A000002", "src/second`file.rs", 20, 22);
  sharedRequest.classification.reviewReason = "Shared original request";
  repeatedRequest.classification.reviewReason = "Shared original request";
  const groups = {
    actionableGroups: [{
      draftKey: "group:A000001,A000002,A000003,A000004",
      question: "Governing group question",
      rows: [
        sharedRequest,
        repeatedRequest,
        assertion("A000003", "src/override.rs", 30, 30),
        assertion("A000004", "src/distinct.rs", 31, 31)
      ]
    }],
    siteOnlyRows: [
      assertion("A000005", "src/site.rs", 40, 40),
      assertion("A000006", "src/open.rs", 50, 50)
    ]
  };
  const {
    buildClarificationExportEntries,
    formatClarificationExportMarkdown
  } = loadFunctions(
    [
      "buildClarificationExportEntries",
      "formatClarificationReference",
      "formatClarificationExportMarkdown",
      "markdownFence",
      "markdownInlineCode"
    ],
    {}
  );
  const entries = buildClarificationExportEntries(
    groups,
    {get: key => draftValues.get(key) || ""}
  );
  assert.deepEqual(entries, [
    {
      requests: [{
        request: "Shared original request",
        references: ["src/first.rs:10", "src/second`file.rs:20-22"]
      }, {
        request: "Request for A000004",
        references: ["src/distinct.rs:31"]
      }],
      response: "  Shared group answer\n    nested"
    },
    {
      requests: [{
        request: "Request for A000003",
        references: ["src/override.rs:30"]
      }],
      response: " Site override "
    },
    {
      requests: [{
        request: "Request for A000005",
        references: ["src/site.rs:40"]
      }],
      response: " Site-only answer "
    }
  ]);
  const rawMarkdown = formatClarificationExportMarkdown(
    entries,
    {auditId: "audit-1", repositoryRevision: "revision-1"}
  );
  assert.match(
    rawMarkdown,
    /Response:\n\n```\n  Shared group answer\n    nested\n```/
  );
  const markdown = formatClarificationExportMarkdown(
    [{
      requests: [{
        request: "First line\n```\nlast line",
        references: ["src/a`b.rs:1"]
      }],
      response: "Use ``` without ambiguity"
    }],
    {auditId: "audit-1", repositoryRevision: "revision-1"}
  );
  assert.match(markdown, /^# Clarification responses$/m);
  assert.match(markdown, /- Answered entries: 1$/m);
  assert.match(markdown, /^## 1$/m);
  assert.match(markdown, /````\nFirst line\n```\nlast line\n````/);
  assert.match(markdown, /- ``src\/a`b\.rs:1``/);
  assert.match(markdown, /````\nUse ``` without ambiguity\n````/);
  assert.doesNotMatch(markdown, /^## .*First line/);
  assert.doesNotMatch(markdown, /src\/open\.rs/);
}

{
  const drafts = new Map();
  const rows = [{assertion: {id: "A"}}, {assertion: {id: "B"}}];
  const group = {draftKey: "group", rows};
  const {clarificationGroupResponse} = loadFunctions(
    ["clarificationGroupResponse"],
    {clarificationDraftStore: {get: key => drafts.get(key) || ""}}
  );
  drafts.set("A", "shared");
  assert.equal(clarificationGroupResponse(group), "");
  drafts.set("B", "shared");
  assert.equal(clarificationGroupResponse(group), "");
  drafts.set("group", "group response");
  assert.equal(clarificationGroupResponse(group), "group response");
  drafts.set("B", "different");
  assert.equal(clarificationGroupResponse(group), "group response");
}

{
  const status = {textContent: ""};
  const {exportClarifications} = loadFunctions(
    ["setTextIfChanged", "exportClarifications"],
    {
      publishClarificationChanges() {},
      buildClarificationExportEntries: () => [],
      clarificationGroups: {},
      clarificationDraftStore: {},
      document: {getElementById: () => status},
      summary: {},
      formatClarificationExportMarkdown() {
        throw new Error("Unanswered clarifications must not be formatted");
      }
    }
  );
  exportClarifications();
  assert.equal(status.textContent, "No answered clarifications to export");
}

/// Minimal DOM node for exercising clarification editor behavior without a browser package.
class FakeElement {
  #className = "";
  #textContent = "";
  #listeners = new Map();

  constructor(tag) {
    this.tagName = tag.toUpperCase();
    this.children = [];
    this.open = false;
    this.value = "";
    this.classNameWrites = 0;
    this.textContentWrites = 0;
  }

  get className() {
    return this.#className;
  }

  set className(value) {
    this.classNameWrites += 1;
    this.#className = value;
  }

  get textContent() {
    return this.#textContent;
  }

  set textContent(value) {
    this.textContentWrites += 1;
    this.#textContent = String(value);
  }

  append(...children) {
    this.children.push(...children);
  }

  replaceChildren(...children) {
    this.children = children;
  }

  addEventListener(name, listener) {
    this.#listeners.set(name, listener);
  }

  setAttribute() {}

  trigger(name) {
    this.#listeners.get(name)?.();
  }

  descendants(tag) {
    const matches = this.tagName === tag.toUpperCase() ? [this] : [];
    for (const child of this.children) {
      if (child instanceof FakeElement) {
        matches.push(...child.descendants(tag));
      }
    }
    return matches;
  }
}

{
  const rows = [
    {
      assertion: {id: "A", path: "src/a.rs", line: 1},
      classification: {reviewReason: "First original request"}
    },
    {
      assertion: {id: "B", path: "src/b.rs", line: 2},
      classification: {reviewReason: "Second original request"}
    }
  ];
  const group = {
    draftKey: "group:A,B",
    question: "Shared question",
    rows
  };
  const drafts = new Map([
    [group.draftKey, "Explicit group answer"],
    ["A", "First site answer"],
    ["B", "Second site answer"]
  ]);
  const list = new FakeElement("ul");
  const editors = new Map();
  const notes = new Map();
  let draftReads = 0;
  let clarificationChangeCount = 0;
  const clarificationDraftStore = {
    get: key => {
      draftReads += 1;
      return drafts.get(key) || "";
    },
    set(key, value) {
      drafts.set(key, value);
      return true;
    },
    status: () => "Saved"
  };
  const {
    renderClarifications,
    refreshClarificationGroupEditor,
    allGroupMembersOverridden
  } = loadFunctions(
    [
      "element",
      "setTextIfChanged",
      "clarificationGroupResponse",
      "allGroupMembersOverridden",
      "refreshClarificationGroupEditor",
      "renderClarifications"
    ],
    {
      document: {
        activeElement: null,
        getElementById: id => id === "clarification-list"
          ? list
          : new FakeElement("span"),
        createElement: tag => new FakeElement(tag)
      },
      clarificationRows: rows,
      clarificationGroups: {actionableGroups: [group], siteOnlyRows: []},
      clarificationDraftStore,
      updateClarificationCounts() {},
      clarificationResponsesFor: () => ({individual: ""}),
      clarificationCategory: () => "actionable",
      clarificationAssertionButton: () => new FakeElement("button"),
      clarificationGroupFor: row => rows.includes(row) ? group : null,
      clarificationGroupsPendingEditorSync: new Set(),
      clarificationChanged() {
        clarificationChangeCount += 1;
      },
      publishClarificationChanges() {},
      clarificationGroupEditors: editors,
      clarificationGroupEditorNotes: notes
    }
  );

  renderClarifications();
  assert.equal(allGroupMembersOverridden(group), true);
  const textarea = list.descendants("textarea")[0];
  const note = list.descendants("p")[0];
  assert.equal(textarea.value, "Explicit group answer");
  assert.equal(textarea.disabled, true);
  assert.match(note.textContent, /All sites have individual overrides/);
  const siteDetails = list.descendants("details")[0];
  siteDetails.open = true;
  siteDetails.trigger("toggle");
  const siteTextarea = siteDetails.descendants("textarea")[0];
  draftReads = 0;
  siteTextarea.value = "First site answer!";
  siteTextarea.trigger("input");
  assert.equal(draftReads, 0);
  assert.equal(
    clarificationDraftStore.get("A"),
    "First site answer!"
  );
  assert.equal(clarificationChangeCount, 1);
  assert.equal(textarea.disabled, true);
  siteTextarea.value = " ";
  siteTextarea.trigger("input");
  assert.ok(draftReads > 0);
  assert.equal(textarea.disabled, false);
  siteTextarea.value = "First site answer";
  siteTextarea.trigger("input");
  assert.equal(textarea.disabled, true);

  const {buildClarificationExportEntries} = loadFunctions(
    ["buildClarificationExportEntries", "formatClarificationReference"],
    {}
  );
  const fullyOverriddenEntries = buildClarificationExportEntries(
    {actionableGroups: [group], siteOnlyRows: []},
    {get: key => drafts.get(key) || ""}
  );
  assert.equal(fullyOverriddenEntries.length, 2);
  assert.deepEqual(
    fullyOverriddenEntries.map(entry => entry.response),
    ["First site answer", "Second site answer"]
  );

  drafts.delete("B");
  refreshClarificationGroupEditor(group);
  assert.equal(allGroupMembersOverridden(group), false);
  assert.equal(textarea.disabled, false);
  assert.equal(note.textContent, "");
  assert.equal(textarea.value, "Explicit group answer");
  const partiallyOverriddenEntries = buildClarificationExportEntries(
    {actionableGroups: [group], siteOnlyRows: []},
    {get: key => drafts.get(key) || ""}
  );
  assert.deepEqual(
    partiallyOverriddenEntries.map(entry => entry.response),
    ["Explicit group answer", "First site answer"]
  );
}

{
  const row = {
    assertion: {id: "A000001", path: "src/lib.rs", line: 3},
    classification: {reviewReason: "Documentation clarification: Question?"}
  };
  const drafts = new Map([["A000001", "Saved response"]]);
  const list = new FakeElement("ul");
  const {renderClarifications} = loadFunctions(
    ["element", "setTextIfChanged", "renderClarifications"],
    {
      document: {
        getElementById: id => id === "clarification-list"
          ? list
          : new FakeElement("span"),
        createElement: tag => new FakeElement(tag)
      },
      clarificationRows: [row],
      clarificationGroups: {actionableGroups: [], siteOnlyRows: [row]},
      clarificationDraftStore: {
        get: key => drafts.get(key) || "",
        set(key, value) {
          const changed = drafts.get(key) !== value;
          drafts.set(key, value);
          return changed;
        },
        status: () => "Saved"
      },
      updateClarificationCounts() {},
      clarificationResponsesFor: () => ({individual: "Saved response"}),
      clarificationCategory: () => "individual",
      clarificationAssertionButton: () => new FakeElement("button"),
      clarificationGroupFor: () => null,
      clarificationGroupsPendingEditorSync: new Set(),
      clarificationChanged() {},
      publishClarificationChanges() {},
      clarificationGroupEditors: new Map()
    }
  );
  renderClarifications();
  const entry = list.children[0];
  const details = entry.descendants("details")[0];
  const summary = entry.descendants("summary")[0];
  const status = entry.children[1];
  assert.equal(entry.descendants("textarea").length, 0);
  details.open = true;
  details.trigger("toggle");
  details.trigger("toggle");
  assert.equal(entry.descendants("textarea").length, 1);
  const textarea = entry.descendants("textarea")[0];
  assert.equal(textarea.value, "Saved response");
  const summaryWrites = summary.textContentWrites;
  const statusTextWrites = status.textContentWrites;
  const statusClassWrites = status.classNameWrites;
  textarea.value = "Another saved response";
  textarea.trigger("input");
  assert.equal(summary.textContentWrites, summaryWrites);
  assert.equal(status.textContentWrites, statusTextWrites);
  assert.equal(status.classNameWrites, statusClassWrites);
  textarea.value = " ";
  textarea.trigger("input");
  assert.equal(summary.textContent, "Add site response");
  assert.equal(status.textContent, "Open");
}

console.log("viewer behavior tests passed");
