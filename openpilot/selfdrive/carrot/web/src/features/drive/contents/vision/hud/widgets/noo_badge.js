"use strict";

import { el, setHidden } from "../dom.js";

/* 기기와 같은 판정. 색 없이도 순정 준비와 실제 모델 입력을 구분한다. */
const LABELS = Object.freeze({
  model: "NOO",
  stock: "순정 지도",
  released: "입력 해제",
  waiting: "NOO 대기",
  no_map: "NOO 지도 없음",
});

export function createNooBadge(doc) {
  const root = el(doc, "div", { class: "chud-noo", text: "NOO", attrs: { role: "status" } });

  function set(state) {
    const label = LABELS[state];
    root.dataset.state = label ? state : "";
    root.textContent = label || "";
    root.setAttribute("aria-label", state === "model" ? "모델 지도" : label || "");
    setHidden(root, !label);
  }

  set(null);
  return { el: root, set };
}
