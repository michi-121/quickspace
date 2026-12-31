import { mount } from 'svelte';
import '@fontsource/ibm-plex-sans/latin-400.css';
import '@fontsource/ibm-plex-sans/latin-500.css';
import '@fontsource/ibm-plex-sans/latin-600.css';
import '@fontsource/ibm-plex-sans/latin-ext-400.css';
import '@fontsource/ibm-plex-sans/latin-ext-600.css';
import './app.css';
import './controls.css';
import App from './App.svelte';
import { followTitleBar } from './lib/theme';

followTitleBar();
mount(App, { target: document.getElementById('app')! });
