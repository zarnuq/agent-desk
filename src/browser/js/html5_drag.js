// The drag events a browser would send, one DataTransfer for all. Null where the pointer has to do it: nothing
// draggable, or the page took the drag over (it cancelled dragstart). Pauses: pages set themselves up after dragstart.
const src = arguments[0].closest('[draggable="true"]'), dst = arguments[1];
if (!src) return null;
const dt = new DataTransfer();
const at = (e) => { const r = e.getBoundingClientRect(); return {clientX: r.x + r.width / 2, clientY: r.y + r.height / 2}; };
const fire = (e, type) => e.dispatchEvent(new DragEvent(type, {bubbles: true, cancelable: true, composed: true,
                                                               dataTransfer: dt, ...at(e)}));
const rest = () => new Promise(ok => setTimeout(ok, 60));
if (!fire(src, 'dragstart')) return null;
return rest().then(() => {
  fire(dst, 'dragenter');
  fire(dst, 'dragover');
  return rest();
}).then(() => {
  const accepted = !fire(dst, 'dragover');  // a drop target cancels dragover
  if (accepted) fire(dst, 'drop');
  fire(src, 'dragend');
  return accepted;
});
