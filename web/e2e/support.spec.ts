import { expect, test } from "./helpers";

// What the app shows in a browser that lacks something it needs. It must
// name the missing feature and say what to do, and never stay on a blank
// or waiting screen.

test.describe("a window without private file storage", () => {
  test.use({ privateWindow: true });

  test("is told what is missing and what works instead", async ({ page, browserName }) => {
    // WebKit refuses the storage in a private window by itself. The other
    // browsers are made to refuse it the same way.
    if (browserName !== "webkit") {
      await page.addInitScript(() => {
        navigator.storage.getDirectory = () => Promise.reject(new DOMException("refused", "SecurityError"));
      });
    }
    await page.goto("./");
    const notice = page.getByRole("alert");
    await expect(notice.getByRole("heading", { name: "This browser cannot run NetWeevil" })).toBeVisible();
    await expect(notice).toContainText("Private file storage for web pages (the origin private file system) is not available");
    await expect(notice).toContainText("open the page in a normal window");
    await expect(notice).toContainText("command line program");
    await expect(page.getByRole("heading", { name: "Open a street network" })).toHaveCount(0);
  });
});

test("a browser without the storage API is told so", async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(Object.getPrototypeOf(navigator.storage), "getDirectory", { value: undefined, configurable: true });
  });
  await page.goto("./");
  const notice = page.getByRole("alert");
  await expect(notice.getByRole("heading", { name: "This browser cannot run NetWeevil" })).toBeVisible();
  await expect(notice).toContainText("Private file storage for web pages (the origin private file system) is not available");
  await expect(notice).toContainText("Use a current version of Chrome, Edge, Firefox or Safari.");
});

test("a browser without WebGL gets a notice in place of the map, and the rest works", async ({ page }) => {
  await page.addInitScript(() => {
    const original = HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, ...rest: unknown[]) {
      if (kind.startsWith("webgl") || kind === "experimental-webgl") return null;
      return (original as (...args: unknown[]) => unknown).call(this, kind, ...rest);
    } as typeof original;
  });
  await page.goto("./");
  await expect(page.locator(".map-unavailable")).toContainText("this browser did not provide WebGL");
  await expect(page.getByRole("heading", { name: "Open a street network" })).toBeVisible();
});
