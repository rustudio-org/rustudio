// Feed the page's mouse button bridge the events browsers send when two buttons overlap.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const script = new vm.Script(html.slice(html.indexOf("// With one mouse button held"), html.indexOf("// Web Audio API backend")));

class PointerEvent extends Event {
  constructor(type, init) {
    super(type, init);
    for (const key of ["button", "buttons", "clientX", "clientY", "pointerType"]) this[key] = init[key];
  }
}

const [LEFT, MIDDLE, RIGHT] = [0, 1, 2];
const BITS = [1, 4, 2];

function boot() {
  const sent = [];
  const window = new EventTarget();
  const send = (event, target) => window.dispatchEvent(Object.defineProperty(event, "target", {value: target}));
  // The page's listeners on `window` hear the canvas's events first. eframe
  // listens for presses on the canvas and for releases on the document.
  const canvas = {dispatchEvent(event) {
    send(event, canvas);
    assert.equal([event.clientX, event.clientY].join(), "12,34");
    if (event.type === "pointerdown" || event.bubbles) sent.push(`${event.type} ${event.button}`);
  }};
  script.runInNewContext({window, PointerEvent, document: {getElementById: () => canvas}});

  let buttons = 0;
  // Only the first press and the last release get an event of their own. Every
  // change in between comes as a move.
  function change(button, target = canvas, pointerType = "mouse") {
    const before = buttons;
    buttons ^= BITS[button];
    const type = !before ? "pointerdown" : !buttons ? "pointerup" : "pointermove";
    send(new PointerEvent(type, {button, buttons, clientX: 12, clientY: 34, pointerType, bubbles: true}), target);
  }
  function move(target = canvas) {
    send(new PointerEvent("pointermove", {button: -1, buttons, clientX: 12, clientY: 34, pointerType: "mouse", bubbles: true}), target);
  }
  // The pointer comes in with a button that was pressed somewhere else.
  const enterWith = button => { buttons = BITS[button]; move(); };
  return {sent, change, move, enterWith};
}

for (const [first, second] of [[RIGHT, LEFT], [LEFT, RIGHT], [LEFT, MIDDLE], [MIDDLE, RIGHT]]) {
  test(`button ${second} is pressed and released while ${first} is held`, () => {
    const {sent, change, move} = boot();
    change(first);
    move();
    change(second);
    move();
    change(second);
    change(first);
    assert.deepEqual(sent, [`pointerdown ${second}`, `pointerup ${second}`]);
  });
}

test("the second button is clicked twice while the first is held", () => {
  const {sent, change} = boot();
  change(RIGHT);
  for (let i = 0; i < 4; i++) change(LEFT);
  assert.deepEqual(sent, ["pointerdown 0", "pointerup 0", "pointerdown 0", "pointerup 0"]);
});

test("the first button is released while the second is held, even off the canvas", () => {
  const {sent, change} = boot();
  change(RIGHT);
  change(LEFT);
  change(RIGHT, {});
  change(LEFT);
  assert.deepEqual(sent, ["pointerdown 0", "pointerup 2"]);
});

test("a drag from the script editor keeps its buttons", () => {
  const {sent, change} = boot();
  const editor = {};
  change(LEFT, editor);
  change(RIGHT);
  change(RIGHT);
  change(LEFT);
  assert.deepEqual(sent, []);
});

test("a second press in the script editor stays there", () => {
  const {sent, change} = boot();
  const editor = {};
  change(RIGHT);
  change(LEFT, editor);
  change(LEFT);
  change(RIGHT);
  assert.deepEqual(sent, []);
});

test("a drag from outside the window doesn't count as the canvas's", () => {
  const {sent, change, enterWith} = boot();
  change(LEFT);
  change(LEFT);
  enterWith(LEFT);
  change(RIGHT);
  change(RIGHT);
  assert.deepEqual(sent, []);
});

test("a pen's buttons are left alone", () => {
  const {sent, change} = boot();
  change(LEFT);
  change(RIGHT, undefined, "pen");
  assert.deepEqual(sent, []);
});
