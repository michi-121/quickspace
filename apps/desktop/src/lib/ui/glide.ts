/**
 * One highlight that glides to the chosen item, instead of every item
 * switching its own on and off (as in the other apps). An action for the box
 * around the items: the chosen one has `data-on="true"`, and `chosen` is
 * whatever changes with the choice.
 */
export function glide(box: HTMLElement, chosen: unknown) {
  void chosen;
  const mark = document.createElement('span');
  mark.className = 'glide';
  mark.setAttribute('aria-hidden', 'true');
  box.prepend(mark);
  let shown = false;

  function place(moving: boolean) {
    const on = box.querySelector<HTMLElement>('[data-on="true"]');
    mark.style.opacity = on ? '1' : '0';
    if (!on) {
      shown = false;
      return;
    }
    // From nowhere it appears in place; only between two items it glides.
    mark.style.transitionDuration = moving && shown ? '' : '0s';
    mark.style.translate = `${on.offsetLeft}px ${on.offsetTop}px`;
    mark.style.width = `${on.offsetWidth}px`;
    mark.style.height = `${on.offsetHeight}px`;
    shown = true;
  }
  place(false);

  let first = true;
  const observer = new ResizeObserver(() => {
    // It always reports once on its own, which must not cut a glide short.
    if (!first) place(false);
    first = false;
  });
  observer.observe(box);
  return {
    // After the page has changed which item is `data-on`.
    update: () => queueMicrotask(() => place(true)),
    destroy: () => observer.disconnect(),
  };
}
