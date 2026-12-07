"""Shared Start screen entrance and live tile motion for the Host web views."""

STYLE = """
:root {
  --content-slide-easing: cubic-bezier(0.1, 0.9, 0.2, 1);
  --metro-press-scale: 0.984;
}
.tile-window {display:grid; flex:1 0 auto; align-self:stretch; min-width:0; overflow:hidden}
.tile-track {display:flex; flex-direction:column; position:relative; isolation:isolate; min-width:0; --peek-x:0%; --peek-y:100%}
.tile-peek {position:absolute; left:var(--peek-x); top:var(--peek-y); width:100%; height:100%; display:flex; flex-direction:column; justify-content:center; gap:6px; overflow:hidden}
@keyframes tile-peek {
  0%,28%,100% {transform:translate(0,0)}
  3%,25% {transform:translate(calc(0% - var(--peek-x)),calc(0% - var(--peek-y)))}
}
@media(prefers-reduced-motion:no-preference) {
  .overview-hero:has(#tile-motion:checked) .tile:not(:focus-visible) .tile-track:has(.tile-peek:not(:empty)),
  #online:not(:focus-visible) .tile-track {
    animation:tile-peek 16s var(--content-slide-easing) var(--peek-delay,2s) infinite;
  }
}
@keyframes win81-tile-enter {
  0% {
    opacity: 0;
    transform: translate3d(72px, 12px, -110px) scale(0.9) rotateY(-10deg);
  }
  18% {
    opacity: 1;
  }
  100% {
    opacity: 1;
    transform: translate3d(0, 0, 0) scale(1) rotateY(0deg);
  }
}
@media (prefers-reduced-motion: no-preference) {
  #live-board.start-enter #kpis article, #tiles.start-enter > .tile {
    transform-origin: left center;
    backface-visibility: hidden;
    will-change: transform, opacity;
    animation: win81-tile-enter 560ms var(--content-slide-easing) var(--start-delay, 0ms) both;
  }
  #tiles.start-enter > .tile:nth-child(1) { --start-delay: 25ms; }
  #tiles.start-enter > .tile:nth-child(2) { --start-delay: 75ms; }
  #tiles.start-enter > .tile:nth-child(3) { --start-delay: 115ms; }
  #tiles.start-enter > .tile:nth-child(4) { --start-delay: 155ms; }
  #tiles.start-enter > .tile:nth-child(5) { --start-delay: 195ms; }
  #tiles.start-enter > .tile:nth-child(6) { --start-delay: 230ms; }
  #tiles.start-enter > .tile:nth-child(n+7) { --start-delay: 265ms; }
}
"""

ENTRANCE_SCRIPT = """
let startEntranceTimer;
function playStartEntrance(board) {
  if (matchMedia('(prefers-reduced-motion: reduce)').matches) return;
  if (!board || board.hidden) return;
  clearTimeout(startEntranceTimer);
  board.classList.remove('start-enter');
  void board.offsetWidth;
  board.classList.add('start-enter');
  startEntranceTimer = setTimeout(() => {
    board.classList.remove('start-enter');
  }, 1050);
}
"""
