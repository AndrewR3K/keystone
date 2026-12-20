<script setup lang="ts">
// The Keystone mark, drawn inline so it can move.
//   assemble: plays once. The two facets close in, then the orange wedge drops and locks them.
//   seat:     loops. The wedge lifts and re-seats. This is the app's "working" signal.
// `tone` picks facet colours: "auto" follows the theme, "dark" is for dark surfaces such as the rail.
withDefaults(defineProps<{ size?: number; motion?: 'none' | 'assemble' | 'seat'; tone?: 'auto' | 'dark' }>(), {
  size: 32,
  motion: 'none',
  tone: 'auto',
})
</script>

<template>
  <svg class="ksm" :class="[motion, tone]" :width="size" :height="size" viewBox="0 0 100 100" aria-hidden="true">
    <polygon class="facet left" points="26,20.8 13,28.5 13,71.5 47.4,91.5 47.4,59 34.4,51" />
    <polygon class="facet right" points="74,20.8 87,28.5 87,71.5 52.6,91.5 52.6,59 65.6,51" />
    <polygon class="wedge" points="50,7 69,18 61,48 50,55 39,48 31,18" />
  </svg>
</template>

<style>
.ksm {
  flex: none;
  display: block;
  overflow: visible;
}
.ksm .wedge {
  fill: var(--accent);
}
.ksm .left {
  fill: var(--mark-left);
}
.ksm .right {
  fill: var(--mark-right);
}
.ksm.dark .left {
  fill: #a7adb1;
}
.ksm.dark .right {
  fill: #f3f1ea;
}
.ksm polygon {
  transform-box: view-box;
  transform-origin: 50% 50%;
}

/* assemble: one orchestrated moment at start-up */
.ksm.assemble .left {
  animation: ksm-left 460ms var(--ease-out) both;
}
.ksm.assemble .right {
  animation: ksm-right 460ms var(--ease-out) both;
}
.ksm.assemble .wedge {
  animation: ksm-drop 420ms var(--ease-spring) 300ms both;
}
@keyframes ksm-left {
  from {
    transform: translate(-14px, 8px);
    opacity: 0;
  }
}
@keyframes ksm-right {
  from {
    transform: translate(14px, 8px);
    opacity: 0;
  }
}
@keyframes ksm-drop {
  from {
    transform: translateY(-30px);
    opacity: 0;
  }
}

/* seat: the loader */
.ksm.seat .wedge {
  animation: ksm-seat 1500ms var(--ease-in-out) infinite;
}
.ksm.seat .left {
  animation: ksm-part-left 1500ms var(--ease-in-out) infinite;
}
.ksm.seat .right {
  animation: ksm-part-right 1500ms var(--ease-in-out) infinite;
}
@keyframes ksm-seat {
  0%,
  18%,
  100% {
    transform: translateY(0);
  }
  50% {
    transform: translateY(-17px);
  }
  78% {
    transform: translateY(1.5px);
  }
  88% {
    transform: translateY(0);
  }
}
@keyframes ksm-part-left {
  0%,
  18%,
  82%,
  100% {
    transform: translateX(0);
  }
  50% {
    transform: translateX(-3px);
  }
}
@keyframes ksm-part-right {
  0%,
  18%,
  82%,
  100% {
    transform: translateX(0);
  }
  50% {
    transform: translateX(3px);
  }
}

@media (prefers-reduced-motion: reduce) {
  .ksm.assemble polygon {
    animation: none;
  }
  .ksm.seat .left,
  .ksm.seat .right {
    animation: none;
  }
  .ksm.seat .wedge {
    animation: ksm-fade 1600ms ease-in-out infinite;
  }
}
@keyframes ksm-fade {
  50% {
    opacity: 0.35;
  }
}
</style>
