// Force-included before every original source: replaces std::chrono's
// steady_clock with one the tests set. Standard headers come first so only
// vds code sees the replacement.
#pragma once
#include <algorithm>
#include <array>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <deque>
#include <filesystem>
#include <fstream>
#include <functional>
#include <iostream>
#include <memory>
#include <mutex>
#include <optional>
#include <span>
#include <sstream>
#include <string>
#include <thread>
#include <utility>
#include <vector>
extern "C" std::int64_t cpp_now_ns;
namespace std::chrono {
struct vds_fake_clock {
  using duration = nanoseconds;
  using rep = duration::rep;
  using period = duration::period;
  using time_point = chrono::time_point<vds_fake_clock>;
  static constexpr bool is_steady = true;
  static time_point now() noexcept { return time_point(duration(cpp_now_ns)); }
};
}
#define steady_clock vds_fake_clock
