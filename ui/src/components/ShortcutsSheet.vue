<script setup lang="ts">
import { overlays, kbd } from '../ui'
import Modal from './Modal.vue'

const groups: { name: string; rows: [string, string][] }[] = [
  {
    name: 'Anywhere',
    rows: [
      ['mod+K', 'Search commands, projects and threads'],
      ['Alt+1 to 6', 'Jump to a section'],
      ['mod+,', 'Open settings'],
      ['Alt+←', 'Go back'],
      ['Alt+→', 'Go forward'],
      ['Alt+N', 'New thread'],
      ['Alt+R', 'Show or hide right panel (Changes, Browser, Files)'],
      ['Alt+B', 'Open Browser tab in right panel'],
      ['Alt+C', 'Open Changes tab in right panel'],
      ['Alt+V', 'Open or hide Live Voice chat'],
      ['mod+`', 'Show or hide bottom panel (Terminal, Output, Console)'],
      ['mod+B', 'Show or hide the left sidebar'],
      ['mod+/', 'This list'],
    ],
  },
  {
    name: 'In a thread',
    rows: [
      ['Enter', 'Send'],
      ['Shift+Enter', 'New line'],
      ['↑', 'Bring back your last message (empty box)'],
      ['Esc', 'Stop the agent'],
      ['/', 'Jump to the message box'],
      ['Alt+M', 'Dictate into message box'],
      ['Alt+C', 'Show or hide changes'],
      ['F2', 'Rename the thread'],
    ],
  },
  {
    name: 'In the code editor',
    rows: [
      ['mod+L', 'Add highlighted lines to Agent Chat (or focus Chat)'],
      ['mod+Shift+L', 'Add highlighted line numbers only to Agent Chat'],
      ['mod+P', 'Go to file'],
      ['mod+S', 'Save'],
      ['Alt+W', 'Close the tab'],
      ['mod+B', 'Show or hide the file list'],
      ['mod+F', 'Find in the file'],
      ['F9', 'Toggle breakpoint on current line'],
      ['F5', 'Start / Continue debugging (Shift+F5 stops)'],
      ['F10 / F11', 'Step Over / Step Into (Shift+F11 Step Out)'],
      ['F1', 'Every editor command'],
    ],
  },
  {
    name: 'Lists and menus',
    rows: [
      ['Right-click', 'Actions for a thread, message, tool call, file or note'],
      ['↑ ↓', 'Move'],
      ['Enter', 'Choose'],
      ['Esc', 'Close'],
    ],
  },
]
const keys = (combo: string) => kbd(combo.replace(/\+/g, '+')).split(' ')
</script>

<template>
  <Modal v-if="overlays.shortcuts" title="Keyboard shortcuts" :width="560" @close="overlays.shortcuts = false">
    <div class="sc">
      <section v-for="g in groups" :key="g.name">
        <h3>{{ g.name }}</h3>
        <dl>
          <template v-for="r in g.rows" :key="r[0]">
            <dt>
              <template v-if="r[0].includes(' to ') || r[0] === 'Right-click' || r[0] === '↑ ↓'"><kbd>{{ kbd(r[0]) }}</kbd></template>
              <template v-else><kbd v-for="k in keys(r[0])" :key="k">{{ k }}</kbd></template>
            </dt>
            <dd>{{ r[1] }}</dd>
          </template>
        </dl>
      </section>
    </div>
  </Modal>
</template>

<style scoped>
.sc {
  display: grid;
  gap: 18px;
  padding: 6px 20px 22px;
  overflow-y: auto;
}
h3 {
  color: var(--ink-2);
  font-size: 12.5px;
  margin-bottom: 6px;
}
dl {
  display: grid;
  grid-template-columns: minmax(96px, 132px) minmax(0, 1fr);
  gap: 7px 14px;
  margin: 0;
  align-items: center;
}
dt {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}
dd {
  margin: 0;
  min-width: 0;
}
@media (max-width: 480px) {
  dl {
    grid-template-columns: minmax(0, 1fr);
    gap: 3px;
  }
  dd {
    margin-bottom: 6px;
  }
}
</style>
