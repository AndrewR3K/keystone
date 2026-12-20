import { createApp } from 'vue'
import '@fontsource-variable/archivo/wdth.css'
import '@fontsource-variable/jetbrains-mono'
import './styles.css'
import App from './App.vue'
import { tip } from './ui'

createApp(App).directive('tip', tip).mount('#app')
