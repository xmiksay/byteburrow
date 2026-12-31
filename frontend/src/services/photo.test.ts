import { describe, it, expect, afterEach, vi } from "vitest";
import { photoService } from "./photo";
import { fetchCall, jsonResponse } from "../utils/fetchMock";

describe("photoService", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("lists without a filter as before", async () => {
    const fetchMock = vi
      .fn()
      .mockImplementation(() => Promise.resolve(jsonResponse([])));
    vi.stubGlobal("fetch", fetchMock);

    await photoService.listByYear(2024);

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe(
      "/api/photo/list/2024",
    );
  });

  it("passes the keyword and colour filter as query params", async () => {
    const fetchMock = vi
      .fn()
      .mockImplementation(() => Promise.resolve(jsonResponse([])));
    vi.stubGlobal("fetch", fetchMock);

    await photoService.listByDay(2024, 5, 2, {
      keyword: "beach",
      color: "sky blue",
    });
    await photoService.listAll({ color: "red" });

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe(
      "/api/photo/list/2024/5/2?keyword=beach&color=sky%20blue",
    );
    expect((await fetchCall(fetchMock.mock.calls[1])).url).toBe(
      "/api/photo?color=red",
    );
  });

  it("searches the whole library with the filter and the page", async () => {
    const fetchMock = vi
      .fn()
      .mockImplementation(() =>
        Promise.resolve(
          jsonResponse({
            items: [],
            page: 2,
            per_page: 50,
            total: 0,
            total_pages: 1,
            filtered: true,
          }),
        ),
      );
    vi.stubGlobal("fetch", fetchMock);

    const page = await photoService.search(
      { keyword: "beach", color: "blue" },
      2,
      50,
    );

    expect((await fetchCall(fetchMock.mock.calls[0])).url).toBe(
      "/api/photo/search?keyword=beach&color=blue&page=2&per_page=50",
    );
    expect(page.page).toBe(2);
  });

  it("seeds tags from the meta, empty only when there is none", async () => {
    const meta = { hash: "ab", tags: ["t1"], keywords: [], custom: {} };
    vi.stubGlobal(
      "fetch",
      vi.fn().mockImplementation(() => Promise.resolve(jsonResponse(meta))),
    );
    expect(await photoService.tags("ab")).toEqual(["t1"]);

    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockImplementation(() =>
          Promise.resolve(
            jsonResponse({ error: "Meta not found" }, false, 404),
          ),
        ),
    );
    expect(await photoService.tags("ab")).toEqual([]);
  });

  it("throws when the meta cannot be fetched, instead of seeding no tags", async () => {
    vi.stubGlobal(
      "fetch",
      vi
        .fn()
        .mockImplementation(() =>
          Promise.resolve(
            jsonResponse({ error: "Internal server error" }, false, 500),
          ),
        ),
    );
    await expect(photoService.tags("ab")).rejects.toThrow(
      "Internal server error",
    );
  });
});
