const src = arguments[0].closest('[draggable="true"]'), dst = arguments[1];
if (!src) return null;
const dt = new DataTransfer();
const at = (e) => { const r = e.getBoundingClientRect(); return {clientX: r.x + r.width / 2, clientY: r.y + r.height / 2}; };
const fire = (e, type) => e.dispatchEvent(new DragEvent(type, {bubbles: true, cancelable: true, composed: true,
                                                               dataTransfer: dt, ...at(e)}));
fire(src, 'dragstart');
fire(dst, 'dragenter');
const accepted = !fire(dst, 'dragover');  // a drop target cancels dragover
if (accepted) fire(dst, 'drop');
fire(src, 'dragend');
return accepted;
