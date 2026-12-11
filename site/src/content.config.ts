import { defineCollection } from 'astro:content';
import { glob } from 'astro/loaders';
import { z } from 'astro/zod';

const docs = defineCollection({
  loader: glob({ pattern: '**/*.md', base: './src/content/docs' }),
  schema: z.object({
    title: z.string(),
    description: z.string(),
    section: z.enum(['Start', 'Concepts', 'Guides', 'Tools', 'Reference']),
    order: z.number(),
    /** Marks a page whose behaviour is being changed by the open fix branch. */
    changing: z.boolean().default(false),
  }),
});

export const collections = { docs };
