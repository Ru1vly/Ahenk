import type { APIRoute } from 'astro';
import { render } from 'astro:content';
import { getOrderedDocs } from '../lib/nav';

/** Strip markdown to plain lowercase words for matching. */
function plain(md: string) {
  return md
    .replace(/```[\s\S]*?```/g, (block) => block.replace(/[^\w\s:]/g, ' '))
    .replace(/<[^>]+>/g, ' ')
    .replace(/[#>*_`|[\]()!-]/g, ' ')
    .replace(/\s+/g, ' ')
    .toLowerCase();
}

export const GET: APIRoute = async () => {
  const docs = await getOrderedDocs();
  const items = await Promise.all(
    docs.map(async ({ doc, index }) => {
      const { headings } = await render(doc);
      return {
        index,
        title: doc.data.title,
        section: doc.data.section,
        description: doc.data.description,
        url: `/docs/${doc.id}`,
        headings: headings.filter((h) => h.depth <= 3).map((h) => ({ text: h.text, slug: h.slug })),
        body: plain(doc.body ?? ''),
      };
    }),
  );
  return new Response(JSON.stringify(items), { headers: { 'Content-Type': 'application/json' } });
};
