// @ts-check
import { defineConfig } from 'astro/config';

// Static site. No integrations: layout, styles and search are hand-written.
export default defineConfig({
  output: 'static',
  trailingSlash: 'ignore',
  markdown: {
    shikiConfig: {
      themes: { light: 'github-light', dark: 'github-dark-dimmed' },
      wrap: false,
    },
  },
});
