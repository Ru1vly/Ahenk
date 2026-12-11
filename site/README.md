# Ahenk docs site

The documentation website for Ahenk, built with [Astro](https://astro.build) as a static site.

```sh
cd site
npm install
npm run dev      # http://localhost:4321
npm run build    # static files in site/dist
npm run check    # type and template checks
```

Pages are Markdown files in `src/content/docs/`. Each one has a `title`, `description`, `section` (Start, Concepts, Guides, Tools or Reference) and `order`. Set `changing: true` on a page that describes behaviour still being fixed; it shows a "Being fixed" mark next to the title.

Inside a page, two bits of HTML are available:

```html
<aside class="note" data-kind="fixing|warning|tip"><p>…</p></aside>
<ol class="steps"><li><span>…</span></li></ol>
```

`dist/` is plain HTML, CSS and a small search script, so it can be served from any static host.
