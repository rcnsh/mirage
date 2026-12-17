// The sitemap: home and every page in src/data/site.ts.
import type { APIRoute } from "astro";
import { pages } from "../data/site";

export const GET: APIRoute = ({ site }) => {
  const urls = ["/", ...pages.map((p) => p.path)].map((path) => `  <url><loc>${new URL(path, site).href}</loc></url>`);
  const body = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${urls.join("\n")}\n</urlset>\n`;
  return new Response(body, { headers: { "Content-Type": "application/xml" } });
};
