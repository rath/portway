// Without scripts the language selector is native and all links stay visible.
const language = document.querySelector("details.lang");
const toggle = document.querySelector(".menu-toggle");
const primary = document.getElementById("primary");

function closeNavigation() {
  toggle?.setAttribute("aria-expanded", "false");
}

if (toggle && primary) {
  toggle.hidden = false;
  toggle.addEventListener("click", () => {
    language.open = false;
    toggle.setAttribute("aria-expanded", String(toggle.getAttribute("aria-expanded") !== "true"));
  });
  primary.addEventListener("click", closeNavigation);
  matchMedia("(max-width: 960px)").addEventListener("change", closeNavigation);
}

function dismissOutside(event) {
  if (!language.contains(event.target)) language.open = false;
  if (!primary?.contains(event.target) && !toggle?.contains(event.target)) closeNavigation();
}

document.addEventListener("pointerdown", dismissOutside);
document.addEventListener("focusin", dismissOutside);
document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  if (language.open) {
    language.open = false;
    language.querySelector("summary").focus();
  } else if (toggle?.getAttribute("aria-expanded") === "true") {
    closeNavigation();
    toggle.focus();
  }
});
