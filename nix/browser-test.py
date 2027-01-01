# Drives the web UI in headless Chromium against the packaged server, run under socket activation.
# It covers what the native tests can't: the WebAssembly bundle, the page, and the browser's WebSocket, including the loading screen's progress through the bundle as it arrives compressed, reconnecting after the server is killed mid-reply, opening a session at its own URL and fetching the UI's files from the root there, opening the page again from the service worker once it's gone, trying again straight away when asked, and not bringing the stored sessions back to a server whose state was wiped.
import os
import re
import shutil
import signal
import socket
import subprocess
import sys
import time

from selenium import webdriver
from selenium.webdriver.chrome.service import Service
from selenium.webdriver.common.by import By
from selenium.webdriver.common.keys import Keys
from selenium.webdriver.support.ui import WebDriverWait

ADDRESS = "127.0.0.1:18080"
state = os.path.join(os.environ["TMPDIR"], "state")
config = os.path.join(os.environ["TMPDIR"], "config.toml")
with open(config, "w") as f:
    f.write('default = { provider = "echo", model = "echo" }\n'
            '[providers.echo]\nkind = "echo"\ndelay_ms = 0\nword_delay_ms = 400\n')


def start_server():
    server = subprocess.Popen(
        [
            "systemd-socket-activate",
            "--listen", ADDRESS,
            f"--setenv=STATE_DIRECTORY={state}",
            "fools-bar-server",
            "--config", config,
        ]
    )
    # Wait for the socket to be bound, which is all a client ever waits on: connecting then starts the server.
    host, port = ADDRESS.split(":")
    for _ in range(100):
        try:
            socket.create_connection((host, int(port))).close()
            return server
        except ConnectionRefusedError:
            time.sleep(0.1)
    raise RuntimeError("the socket was never bound")


options = webdriver.ChromeOptions()
options.binary_location = os.environ["CHROMIUM"]
for arg in ["--headless=new", "--no-sandbox", "--disable-dev-shm-usage", "--disable-gpu", "--enable-logging=stderr"]:
    options.add_argument(arg)
driver = webdriver.Chrome(options=options, service=Service(os.environ["CHROMEDRIVER"]))
wait = WebDriverWait(driver, 30)


def find(selector):
    return driver.find_element(By.CSS_SELECTOR, selector)


def text_of(selector):
    elements = driver.find_elements(By.CSS_SELECTOR, selector)
    return elements[0].text if elements else None


def status():
    return text_of(".status .state")


def seconds_to_next_try():
    match = re.fullmatch(r"disconnected, trying again in (\d+)s", status() or "")
    return int(match[1]) if match else None


server = start_server()
try:
    # On a slow connection the loading screen counts through the bundle, then makes way for the UI.
    driver.execute_cdp_cmd("Network.enable", {})
    driver.execute_cdp_cmd(
        "Network.emulateNetworkConditions",
        {"offline": False, "latency": 0, "downloadThroughput": 1_000_000, "uploadThroughput": 1_000_000},
    )
    driver.get(f"http://{ADDRESS}/")
    wait.until(lambda _: re.fullmatch(r"Loading… [\d.]+ of [\d.]+ MB", text_of(".loading p") or ""))
    wait.until(lambda _: not driver.find_elements(By.CSS_SELECTOR, ".loading"))
    # The page knows which web UI it is from the bundle's tag, to tell when the server serves another.
    version = driver.execute_script("return window.foolsBarWebVersion")
    assert re.fullmatch(r"[0-9a-f]{16}", version or ""), version
    encoded, decoded = driver.execute_script(
        "const [e] = performance.getEntriesByName(new URL('fools-bar-web_bg.wasm', document.baseURI).href);"
        "return [e.encodedBodySize, e.decodedBodySize];"
    )
    assert encoded < decoded / 2, (encoded, decoded)
    driver.execute_cdp_cmd(
        "Network.emulateNetworkConditions",
        {"offline": False, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1},
    )
    driver.execute_cdp_cmd("Network.disable", {})
    wait.until(lambda _: status() == "connected")

    find(".new-session input").send_keys("browser")
    find(".new-session button").click()
    wait.until(lambda _: text_of(".session h2") == "browser")

    # A command's name is listed as it's typed, Tab completes it, and its arguments are explained.
    find(".post input").send_keys("/rep")
    wait.until(lambda _: (text_of(".command-help li.selected code") or "").startswith("/repository"))
    find(".post input").send_keys(Keys.TAB)
    wait.until(lambda _: find(".post input").get_attribute("value") == "/repository ")
    wait.until(lambda _: text_of(".command-help .current") == "<url>")
    find(".post input").send_keys(Keys.BACKSPACE * len("/repository "))
    wait.until(lambda _: not driver.find_elements(By.CSS_SELECTOR, ".command-help"))

    find(".post input").send_keys("one two three four five six")
    find(".post button").click()
    wait.until(lambda _: (text_of(".message.assistant.streaming .text") or "").startswith("one two "))

    # Killed outright, as a crash would; the page reconnects to the next run and the reply carries on.
    server.send_signal(signal.SIGKILL)
    server.wait()
    wait.until(lambda _: seconds_to_next_try() is not None)
    server = start_server()
    wait.until(lambda _: status() == "connected")
    wait.until(lambda _: driver.find_elements(By.CSS_SELECTOR, ".message.assistant:not(.streaming)"))

    replies = [e.text for e in driver.find_elements(By.CSS_SELECTOR, ".message.assistant .text")]
    assert replies == ["one two three four five six"], replies

    # The session has its own URL, at which the server serves the page, which opens on the session.
    assert re.fullmatch(rf"http://{ADDRESS}/sessions/\w+", driver.current_url), driver.current_url
    driver.refresh()
    wait.until(lambda _: text_of(".message.assistant .text") == "one two three four five six")
    # Every file the page fetches there is one of the UI's, from its root, rather than the page again from under the session's path.
    stray = driver.execute_script(
        "return performance.getEntriesByType('resource').map((e) => e.name).filter((n) => n.includes('/sessions/'))"
    )
    assert not stray, stray

    # With the server gone, the page still opens from the service worker's copy, showing the session as last stored.
    driver.execute_async_script("navigator.serviceWorker.ready.then(() => arguments[0]())")
    server.send_signal(signal.SIGKILL)
    server.wait()
    driver.refresh()
    wait.until(lambda _: text_of(".sessions li a") == "browser")
    find(".sessions li a").click()
    wait.until(lambda _: text_of(".message.assistant .text") == "one two three four five six")
    wait.until(lambda _: seconds_to_next_try() is not None)

    # Going back leaves the session for the list rather than leaving the page.
    driver.back()
    wait.until(lambda _: text_of(".placeholder") == "Pick a session or start one.")
    assert driver.current_url == f"http://{ADDRESS}/", driver.current_url

    # The server comes back with its state wiped: the page sets its copies aside rather than merging them into the new state.
    # It's been failing long enough to wait a while before the next try, which the button brings forward.
    shutil.rmtree(state)
    wait.until(lambda _: (seconds_to_next_try() or 0) >= 8)
    server = start_server()
    find(".status .retry").click()
    WebDriverWait(driver, 5).until(lambda _: status() == "connected")
    wait.until(lambda _: not driver.find_elements(By.CSS_SELECTOR, ".sessions li"))
    driver.refresh()
    wait.until(lambda _: status() == "connected")
    assert not driver.find_elements(By.CSS_SELECTOR, ".sessions li"), "the old session came back"
    print("browser test passed")
except Exception:
    print(driver.page_source, file=sys.stderr)
    raise
finally:
    driver.quit()
    server.kill()
