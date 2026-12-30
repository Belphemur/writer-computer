"""`python3 -I test_opencode_releases.py`: no network."""
import os, sys, unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import opencode_releases as o  # noqa: E402


def release(tag, **more):
    return {"tag_name": tag, "draft": False, "prerelease": False, "body": "", **more}


class Releases(unittest.TestCase):
    def test_only_newer_published_releases_of_opencode_itself_oldest_first(self):
        rs = [release("v2.10.0"), release("cli-rs-v9.0.0"), release("v2.9.1"), release("v2.7.0"), release("v1.99.0"),
              release("v3.0.0", prerelease=True), release("v2.11.0", draft=True), release("v2.12.0-beta.1")]
        self.assertEqual([r["tag_name"] for r in o.newer(rs, "2.7.0")], ["v2.9.1", "v2.10.0"])

    def test_a_since_that_is_no_version_is_an_error(self):
        with self.assertRaises(ValueError):
            o.newer([], "latest")

    def test_the_list_is_read_until_the_pin_is_on_it(self):
        # the other programs of the repository fill the first pages; a backport of an old major is not the pin
        pages = [[release("v2.9.0")] + [release(f"cli-rs-v0.{n}.0") for n in range(99)],
                 [release("v1.99.9"), release("v2.8.0")],
                 [release("v2.7.0"), release("v2.6.0")],
                 [release("v2.5.0")]]
        read = []
        found = o.releases_down_to("2.7.0", lambda n: read.append(n) or pages[n - 1])
        self.assertEqual(read, [1, 2, 3])
        self.assertEqual([r["tag_name"] for r in o.newer(found, "2.7.0")], ["v2.8.0", "v2.9.0"])

    def test_the_end_of_the_list_ends_the_reading(self):
        self.assertEqual(len(o.releases_down_to("2.7.0", lambda n: [release("v2.8.0")] if n == 1 else [])), 1)

    def test_a_pin_that_is_never_reached_is_an_error_not_a_short_list(self):
        with self.assertRaises(ValueError):
            o.releases_down_to("2.7.0", lambda n: [release("v2.8.0")])

    def test_the_notes_lose_their_links_and_keep_their_words(self):
        self.assertEqual(o.readable("- Removed `webfetch` (use fetch). ([#1](https://x/1), [#2](https://x/2))\r\n"),
                         "- Removed `webfetch` (use fetch).")

    def test_the_pinned_version_is_found_and_read(self):
        self.assertIsNotNone(o.key(open(o.VERSION_FILE).read()))


if __name__ == "__main__":
    unittest.main()
