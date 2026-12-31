import { client, unwrap } from "../utils/api";
import type { PhotoSearchPage } from "../api";
import type { Photo, PhotoFilter } from "../types";

export const photoService = {
  listAll(filter: PhotoFilter = {}): Promise<Photo[]> {
    return unwrap(client.GET("/api/photo", { params: { query: filter } }));
  },

  listByYear(year: number, filter: PhotoFilter = {}): Promise<Photo[]> {
    return unwrap(
      client.GET("/api/photo/list/{year}", {
        params: { path: { year }, query: filter },
      }),
    );
  },

  listByMonth(
    year: number,
    month: number,
    filter: PhotoFilter = {},
  ): Promise<Photo[]> {
    return unwrap(
      client.GET("/api/photo/list/{year}/{month}", {
        params: { path: { year, month }, query: filter },
      }),
    );
  },

  listByDay(
    year: number,
    month: number,
    day: number,
    filter: PhotoFilter = {},
  ): Promise<Photo[]> {
    return unwrap(
      client.GET("/api/photo/list/{year}/{month}/{day}", {
        params: { path: { year, month, day }, query: filter },
      }),
    );
  },

  /**
   * The tags of the photo with hex hash `hash`, to seed a tag editor: `[]`
   * only when it has no meta yet (404); any other failure throws, so a
   * failed fetch never reads as "no tags" and a save never wipes them.
   */
  async tags(hash: string): Promise<string[]> {
    const result = await client.GET("/api/storage/meta/{hash}", {
      params: { path: { hash } },
    });
    if (result.response.status === 404) return [];
    return (await unwrap(Promise.resolve(result))).tags;
  },

  /** One page of the photos matching `filter` across the whole library, newest first. */
  search(
    filter: PhotoFilter,
    page = 1,
    perPage = 100,
  ): Promise<PhotoSearchPage> {
    return unwrap(
      client.GET("/api/photo/search", {
        params: { query: { ...filter, page, per_page: perPage } },
      }),
    );
  },
};
