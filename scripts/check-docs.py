"""Check that the guide links to working API references under the Pages subpath."""

from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import urlsplit


class Links(HTMLParser):
    def __init__(self):
        super().__init__()
        self.urls = set()

    def handle_starttag(self, tag, attrs):
        if tag == "a":
            url = urlsplit(dict(attrs).get("href", ""))
            if not url.scheme and not url.netloc and url.path:
                self.urls.add(url)


site = Path("build/site")
links = Links()
links.feed((site / "index.html").read_text())
methods = {
    "python": 'id="BmapConnection.battery"',
    "rust": 'id="method.battery"',
    "cpp": "battery()",
}
for url in links.urls:
    target = site / url.path
    if target.is_dir():
        target /= "index.html"
    if not target.is_file() or not target.resolve().is_relative_to(site.resolve()):
        raise SystemExit(f"Broken local link from the documentation home page: {url.path}")
    html = target.read_text()
    if url.fragment and f'id="{url.fragment}"' not in html:
        raise SystemExit(f"Missing anchor: {url.geturl()}")
    language = url.path.split("/")[0]
    if language in methods and methods[language] in html:
        del methods[language]
if methods:
    raise SystemExit(f"Missing BmapConnection battery method for {', '.join(methods)}")
