# BMAP API reference

Use bosectl to control paired Bose headphones over Bluetooth. Each library
provides a `BmapConnection` for reading the headset's state and changing its
settings. Check [device support](https://github.com/aaronsb/bosectl#supported-devices)
before choosing which controls to expose in your app.

| Library | API reference | Connection methods |
| --- | --- | --- |
| Python | [pybmap](python/pybmap.html) | [BmapConnection](python/pybmap/connection.html#BmapConnection) |
| Rust | [bmap](rust/bmap/index.html) | [BmapConnection](rust/bmap/connection/struct.BmapConnection.html) |
| C++17 | [bmap](cpp/namespacebmap.html) | [BmapConnection](cpp/classbmap_1_1_bmap_connection.html) |

## Read the battery level

Pair and connect the headphones in your operating system first. These examples
let the library find the connected headset and print its battery percentage.
Python supports Linux and macOS. The Rust and C++ Bluetooth transports use Linux.

=== "Python"

    ```python
    import pybmap

    with pybmap.connect() as dev:
        print(f"{dev.battery()}%")
    ```

=== "Rust"

    ```rust
    fn main() -> bmap::BmapResult<()> {
        let dev = bmap::connect(None, None)?;
        println!("{}%", dev.battery()?);
        Ok(())
    }
    ```

=== "C++"

    ```cpp
    #include "bmap.h"
    #include <iostream>

    int main() {
        auto dev = bmap::connect();
        std::cout << static_cast<int>(dev->battery()) << "%\n";
    }
    ```

## Explore further

- See how [bosectl-qt](https://github.com/aaronsb/bosectl-qt) uses the C++ library to put headphone controls in the Linux system tray.
- Follow a request from the [connection to the Bluetooth transport](architecture.md#connection-lifecycle).
- [Add a device configuration](architecture.md#adding-a-new-device) or [share a hardware report](https://github.com/aaronsb/bosectl/issues/new?template=device-report.yml).

This site tracks [integration](https://github.com/aaronsb/bosectl/tree/integration).
Some APIs may be newer than the [latest release](https://github.com/aaronsb/bosectl/releases/latest).
