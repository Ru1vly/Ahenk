import { getCollection, type CollectionEntry } from 'astro:content';

export type Doc = CollectionEntry<'docs'>;

export const SECTIONS = ['Start', 'Concepts', 'Guides', 'Tools', 'Reference'] as const;

/** All docs in reading order, each with its two-digit index number. */
export async function getOrderedDocs() {
  const docs = await getCollection('docs');
  docs.sort((a, b) => a.data.order - b.data.order);
  return docs.map((doc, i) => ({ doc, index: String(i + 1).padStart(2, '0') }));
}

export const REPO = 'https://github.com/Ru1vly/ahenk';
