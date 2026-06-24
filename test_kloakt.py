"""Unit tests for the pure logic in kloakt.py (search / crawl).

These mock out the subprocess-backed primitives (extract_fields, extract, search)
so they run without the kloakt binary or any network. Run with:

    python -m unittest test_kloakt.py -v
"""

import unittest
from unittest import mock

import kloakt


def _fields(hrefs, texts, url="https://ex.com/page"):
    """Shape of an extract_fields() result for the search() link schema."""
    return {"url": url, "data": {"_hrefs": hrefs, "_texts": texts}}


class SearchTests(unittest.TestCase):
    def test_absolutizes_and_dedups(self):
        with mock.patch.object(kloakt, "extract_fields", return_value=_fields(
            ["/a", "/a", "https://other.com/b", "page2"], ["A", "A2", "B", "P2"],
        )):
            out = kloakt.search("https://ex.com/page")
        urls = [o["url"] for o in out]
        self.assertIn("https://ex.com/a", urls)            # relative -> absolute
        self.assertIn("https://other.com/b", urls)         # already absolute
        self.assertIn("https://ex.com/page2", urls)        # relative to the page
        self.assertEqual(urls.count("https://ex.com/a"), 1)  # de-duplicated

    def test_pairs_href_with_text(self):
        with mock.patch.object(kloakt, "extract_fields", return_value=_fields(
            ["/a"], ["Hello"],
        )):
            out = kloakt.search("https://ex.com/page")
        self.assertEqual(out[0]["text"], "Hello")

    def test_same_domain_filter(self):
        with mock.patch.object(kloakt, "extract_fields", return_value=_fields(
            ["/in", "https://other.com/out"], ["in", "out"],
        )):
            out = kloakt.search("https://ex.com/page", same_domain=True)
        urls = [o["url"] for o in out]
        self.assertIn("https://ex.com/in", urls)
        self.assertNotIn("https://other.com/out", urls)

    def test_query_filter_and_skips_non_http(self):
        with mock.patch.object(kloakt, "extract_fields", return_value=_fields(
            ["/login", "/signup", "mailto:x@y.com", "javascript:void(0)"],
            ["Login", "Sign up", "Email", "JS"],
        )):
            out = kloakt.search("https://ex.com/page", query="sign")
        # Only /signup matches "sign"; mailto: and javascript: are dropped (non-http).
        self.assertEqual([o["url"] for o in out], ["https://ex.com/signup"])

    def test_max_links_cap(self):
        with mock.patch.object(kloakt, "extract_fields", return_value=_fields(
            ["/1", "/2", "/3", "/4"], ["1", "2", "3", "4"],
        )):
            out = kloakt.search("https://ex.com/page", max_links=2)
        self.assertEqual(len(out), 2)

    def test_empty_hrefs(self):
        with mock.patch.object(kloakt, "extract_fields", return_value=_fields(None, None)):
            out = kloakt.search("https://ex.com/page")
        self.assertEqual(out, [])


class CrawlTests(unittest.TestCase):
    def _page(self, url, title="T"):
        return kloakt.Page(url=url, title=title, content="body", meta={}, elapsed_ms=1)

    def test_bfs_visits_unique_pages_and_breaks_cycles(self):
        pages = {
            "https://ex.com/": self._page("https://ex.com/"),
            "https://ex.com/a": self._page("https://ex.com/a"),
            "https://ex.com/b": self._page("https://ex.com/b"),
        }
        links = {
            "https://ex.com/": [
                {"url": "https://ex.com/a", "text": "a"},
                {"url": "https://ex.com/b", "text": "b"},
                {"url": "https://ex.com/a", "text": "dup"},   # duplicate
            ],
            "https://ex.com/a": [{"url": "https://ex.com/", "text": "home"}],  # cycle back
            "https://ex.com/b": [],
        }
        with mock.patch.object(kloakt, "extract", side_effect=lambda url, **kw: pages[url.split("#")[0]]), \
             mock.patch.object(kloakt, "search", side_effect=lambda url, **kw: links.get(url.split("#")[0], [])):
            out = kloakt.crawl("https://ex.com/", max_pages=10, max_depth=2)
        urls = sorted(p["url"] for p in out)
        self.assertEqual(urls, ["https://ex.com/", "https://ex.com/a", "https://ex.com/b"])

    def test_max_pages_cap(self):
        many = [{"url": f"https://ex.com/{i}", "text": str(i)} for i in range(20)]
        with mock.patch.object(kloakt, "extract", side_effect=lambda url, **kw: self._page(url)), \
             mock.patch.object(kloakt, "search", side_effect=lambda url, **kw: many):
            out = kloakt.crawl("https://ex.com/start", max_pages=3, max_depth=2)
        self.assertEqual(len(out), 3)

    def test_records_errors_without_aborting(self):
        with mock.patch.object(kloakt, "extract", side_effect=RuntimeError("boom")), \
             mock.patch.object(kloakt, "search", return_value=[]):
            out = kloakt.crawl("https://ex.com/", max_pages=2, max_depth=1)
        self.assertEqual(len(out), 1)
        self.assertEqual(out[0]["error"], "boom")

    def test_same_domain_default_excludes_other_hosts(self):
        links = {"https://ex.com/": [{"url": "https://other.com/x", "text": "x"}]}
        with mock.patch.object(kloakt, "extract", side_effect=lambda url, **kw: self._page(url)), \
             mock.patch.object(kloakt, "search", side_effect=lambda url, **kw: links.get(url.split("#")[0], [])):
            out = kloakt.crawl("https://ex.com/", max_pages=10, max_depth=2)
        self.assertEqual([p["url"] for p in out], ["https://ex.com/"])  # other.com not followed


if __name__ == "__main__":
    unittest.main()
