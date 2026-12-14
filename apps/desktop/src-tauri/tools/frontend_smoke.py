"""Run against pnpm dev, a VITE_PERF=1 preview or a normal production preview.

    python -m pip install playwright
    python -m playwright install chromium
    python apps/desktop/src-tauri/tools/frontend_smoke.py
    python apps/desktop/src-tauri/tools/frontend_smoke.py --port 1420 --channel msedge --long
    python apps/desktop/src-tauri/tools/frontend_smoke.py --port 4173 --production --long

Only the browser mocks are exercised. No installed app, account or replay is needed.
"""

import argparse
import re
from urllib.parse import unquote, urlencode, urlsplit

from playwright.sync_api import Page, Route, expect, sync_playwright


def first_run(page: Page) -> None:
    page.goto("/?source=mock-fast")
    dialog = page.locator("dialog[open]")
    expect(dialog.locator("#discovery-title")).to_be_focused()
    assert dialog.get_by_role("region").evaluate("e => e.scrollTop") == 0
    page.keyboard.press("Control+k")
    expect(dialog).to_have_count(1)
    for _ in range(6):
        page.keyboard.press("Tab")
        assert page.evaluate("!!document.activeElement.closest('dialog')")
    dialog.get_by_role("button", name="开始使用").click()
    expect(dialog).to_have_count(0)
    page.wait_for_function("JSON.parse(localStorage.getItem('tokencup.mock.settings'))?.discoverySeen")
    page.reload()
    home = page.locator('nav a[href="/"]')
    expect(home).to_be_visible()
    home.focus()
    page.keyboard.press("Control+k")
    search = dialog.get_by_role("combobox")
    expect(search).to_be_focused()
    search.fill("项目")
    search.evaluate("""e => e.dispatchEvent(new KeyboardEvent('keydown', {
        key: 'Enter', isComposing: true, bubbles: true
    }))""")
    expect(search).to_be_focused()
    page.keyboard.press("Escape")
    expect(home).to_be_focused()


def overview(page: Page) -> None:
    picker = page.locator("main .tc-range:visible")
    tabs = picker.get_by_role("tab")
    tabs.first.press("ArrowRight")
    expect(tabs.nth(1)).to_have_attribute("aria-selected", "true")
    calendar = picker.locator("button[aria-haspopup=dialog]")
    calendar.click()
    day = picker.locator("button[data-day]:focus")
    expect(day).to_have_count(1)
    stamp = day.get_attribute("data-day")
    page.keyboard.press("PageUp")
    expect(day).not_to_have_attribute("data-day", stamp)
    page.keyboard.press("Escape")
    expect(calendar).to_be_focused()
    tabs.first.click()
    # Resize events target the window, not a DOM node.
    sub_filter = page.locator(".tc-subscription-filter:visible")
    sub_filter.click()
    expect(page.get_by_role("listbox")).to_be_visible()
    page.set_viewport_size({"width": 1280, "height": 820})
    expect(page.get_by_role("listbox")).to_have_count(0)
    expect(sub_filter).to_have_attribute("aria-expanded", "false")
    page.set_viewport_size({"width": 960, "height": 640})
    output = page.get_by_role("button", name=re.compile("^输出速度明细"))
    output.scroll_into_view_if_needed()
    expect(output).to_be_enabled()
    output.click()
    detail = page.get_by_role("dialog")
    expect(detail).to_contain_text("近 60 秒")
    expect(detail).to_contain_text("近 5 分钟")
    expect(detail).to_contain_text("可能滞后")
    page.keyboard.press("Escape")
    expect(output).to_be_focused()


def project_search(page: Page) -> None:
    page.goto("/projects?source=mock-large")
    active = page.locator('main ul button[aria-current="true"]:visible')
    expect(active).to_have_count(1)
    page.get_by_role("searchbox").first.fill("nonexistent-project-query-9852")
    expect(page.get_by_text("找不到匹配的项目或路径").first).to_be_visible()
    expect(page.get_by_role("button", name="隐藏项目", exact=True)).to_have_count(0)
    page.keyboard.press("Control+k")
    dialog = page.locator("dialog[open]")
    dialog.get_by_role("combobox").fill("project-155")
    expect(dialog.get_by_text("project-155", exact=True)).to_be_visible()
    page.keyboard.press("Enter")
    expect(active).to_have_attribute("title", re.compile("project-155"))
    assert page.locator("main ul button[title]:visible").count() <= 30


def undo_project(page: Page) -> None:
    page.goto("/projects?source=mock-fast")
    active = page.locator('main ul button[aria-current="true"]:visible')
    expect(active).to_have_count(1)
    original = active.get_attribute("title")
    assert original
    page.get_by_role("button", name="隐藏项目", exact=True).click()
    undo = page.get_by_role("button", name="撤销", exact=True)
    expect(undo).to_be_visible()
    undo.focus()
    # A keyboard user can take longer than the normal six-second timeout.
    page.wait_for_timeout(6400)
    expect(undo).to_be_focused()
    page.keyboard.press("Enter")
    expect(undo).to_have_count(0)
    restored = page.locator("main ul button[title]:visible").and_(page.get_by_title(original, exact=True))
    expect(restored).to_have_count(1)


def history(page: Page, long: bool) -> None:
    page.evaluate("sessionStorage.setItem('tokencup.range', '30d')")
    page.goto("/sessions?source=mock-large")
    rows = page.locator('li[id^="session-"]')
    expect(rows).to_have_count(60)
    head = rows.first.get_attribute("id")
    page.get_by_role("button", name="下一页", exact=True).first.click()
    expect(rows.first).not_to_have_attribute("id", head)
    expect(rows).to_have_count(60)
    second_page = rows.first.get_attribute("id")
    if long:
        page.locator("main").evaluate("e => e.scrollTop = 1200")
        page.wait_for_function("document.querySelector('main').scrollTop > 1100")
        page.locator('nav a[href="/"]').click()
        expect(rows).to_have_count(0, timeout=23000)
        page.locator('nav a[href="/sessions"]').click()
        expect(rows.first).to_have_attribute("id", second_page)
        page.wait_for_function("document.querySelector('main').scrollTop > 1100")
    harness, device, session = map(unquote, second_page[len("session-"):].split(":"))
    query = {"source": "mock-large", "session": session, "h": harness}
    if device:
        query["device"] = device
    page.goto("/sessions?" + urlencode(query))
    opened = rows.locator("button[aria-expanded=true]")
    expect(opened).to_have_count(1)
    expect(rows.filter(has=page.locator("button[aria-expanded=true]"))).to_have_attribute("id", second_page)
    opened.click()
    page.wait_for_function("!new URLSearchParams(location.search).has('session')")
    expect(opened).to_have_count(0)
    page.goto("/sessions?source=mock-large&session=missing-synthetic-session")
    expect(page.get_by_role("status").filter(has_text="找不到这个会话")).to_be_visible()


def widget(page: Page) -> None:
    page.goto("/settings?source=mock-fast#widget")
    sidebar = page.locator(".tc-widget-toggle")
    toggle = page.locator("#widget [role=switch]").first
    expect(toggle).to_be_visible()
    if sidebar.get_attribute("aria-pressed") == "true":
        sidebar.click()
    expect(toggle).to_have_attribute("aria-checked", "false")
    page.evaluate("window.savedOpen = window.open; window.open = () => null")
    try:
        toggle.click()
        expect(page.get_by_text("浮窗状态未能更改", exact=False).first).to_be_visible()
        expect(toggle).to_have_attribute("aria-checked", "false")
        expect(sidebar).to_have_attribute("aria-pressed", "false")
    finally:
        page.evaluate("window.open = window.savedOpen")
    with page.expect_popup() as pending:
        sidebar.click()
    popup = pending.value
    expect(toggle).to_have_attribute("aria-checked", "true")
    surface = popup.locator(".widget-surface:has(.ccp-open)")
    expect(surface).to_be_visible()
    surface.click(button="right")
    hide = popup.get_by_role("menuitem").filter(has_text="隐藏浮窗")
    expect(hide).to_be_visible()
    with popup.expect_event("close"):
        hide.click()
    expect(sidebar).to_have_attribute("aria-pressed", "false")
    expect(toggle).to_have_attribute("aria-checked", "false")


def navigation(page: Page) -> None:
    page.goto("/?source=mock-fast")
    for language in ["zh", "en"]:
        if language == "en":
            page.get_by_text("EN", exact=True).first.click()
        expect(page.locator("html")).to_have_attribute("lang", re.compile("^" + language))
        for w, h in [(960, 640), (1100, 640), (1280, 820)]:
            page.set_viewport_size({"width": w, "height": h})
            page.wait_for_function("""() => {
                const links = [...document.querySelectorAll("aside nav a,aside .tc-widget-toggle")];
                return links.length === 10 && links.every(e => {
                    const r = e.getBoundingClientRect();
                    return e.getAttribute("aria-label") && r.left >= 0 && r.top >= 0 &&
                        r.bottom < innerHeight && r.width >= 32 &&
                        e.contains(document.elementFromPoint(r.x + r.width/2, r.y + r.height/2));
                });
            }""")


def startup_recovery(page: Page) -> None:
    """A missing production chunk should leave a localized, working reload action."""
    pattern = re.compile(r"/assets/DashboardRoot-[^/]+\.js$")
    page.evaluate("localStorage.setItem('tokencup.lang', 'en')")
    intercepted = False

    def block_root(route: Route) -> None:
        nonlocal intercepted
        intercepted = True
        route.abort()

    page.route(pattern, block_root)
    panel = page.locator("#tc-recovery")
    try:
        page.goto("/")
        expect(panel).to_be_visible()
        assert intercepted, "No dashboard module intercepted"
        expect(panel).to_contain_text("couldn't load")
    finally:
        page.unroute(pattern, block_root)
    panel.get_by_role("button", name="Retry").click()
    expect(page.locator('nav a[href="/"]')).to_be_visible()
    expect(panel).to_be_hidden()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=1420)
    parser.add_argument("--channel", choices=["chromium", "msedge", "chrome"], default="chromium")
    parser.add_argument("--long", action="store_true", help="Check focused undo and state after hidden pages are evicted")
    parser.add_argument("--production", action="store_true", help="Exercise a normal preview with profiling disabled")
    args = parser.parse_args()
    origin = f"http://127.0.0.1:{args.port}"
    errors = []

    def watch(tab: Page) -> None:
        tab.on("pageerror", lambda err: errors.append(str(err)))

    def local_only(route) -> None:
        url = urlsplit(route.request.url)
        if f"{url.scheme}://{url.netloc}" == origin and not url.path.startswith("/__perf/"):
            route.continue_()
        else:
            route.abort()

    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel=None if args.channel == "chromium" else args.channel)
        context = browser.new_context(
            base_url=origin, locale="zh-CN", viewport={"width": 960, "height": 640},
            reduced_motion="reduce", service_workers="block",
        )
        context.route("**/*", local_only)
        context.on("page", watch)
        context.set_default_timeout(10000)
        context.add_init_script("localStorage.setItem('tokencup.mock.activity','idle')")
        if args.production:
            # Keep the large project and session fixtures without enabling the perf module.
            context.add_init_script("""if (new URLSearchParams(location.search).get('source') === 'mock-large')
                window.__CCP_MOCK_LARGE__ = true""")
        try:
            page = context.new_page()
            checks = [first_run, overview, project_search, history, widget, navigation]
            if args.long:
                checks.insert(3, undo_project)
            if args.production:
                checks.append(startup_recovery)
            for check in checks:
                if check is history:
                    history(page, args.long)
                else:
                    check(page)
                if check is first_run:
                    assert page.evaluate("typeof window.ccpTour") == ("undefined" if args.production else "function")
                assert not errors, errors
                print(f"OK  {check.__name__}", flush=True)
        finally:
            context.close()
            browser.close()


if __name__ == "__main__":
    main()
