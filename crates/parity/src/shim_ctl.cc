// SPDX-License-Identifier: AGPL-3.0-only
// vdsctl's requests and modalias parsing for tests/ctl.rs.
#include <algorithm>
#include <cstring>
#include <string>
#include <vector>

#include "vds_profile.hh"
#include "vdsctl_common.hh"

extern "C" {
// args: NUL-terminated strings, the program name first. Writes the request,
// or "error: ..." (help is not covered).
std::size_t cpp_ctl(const char *args, std::size_t n, char *out, std::size_t cap) {
  std::string buffer(args, n);
  std::vector<char *> argv;
  for (std::size_t at = 0; at < n; at += std::strlen(&buffer[at]) + 1)
    argv.push_back(&buffer[at]);
  const int argc = static_cast<int>(argv.size());
  const auto echo = [](const std::string &request) { return request; };
  std::string text;
  try {
    if (argc < 2)
      throw std::runtime_error("command is required");
    using vds::VdsctlCommand;
    switch (vds::parse_vdsctl_command(argv[1])) {
    case VdsctlCommand::Attach: text = vds::run_vdsctl_attach(argc, argv.data(), echo); break;
    case VdsctlCommand::Detach: text = vds::run_vdsctl_detach(argc, argv.data(), echo); break;
    case VdsctlCommand::List: text = vds::run_vdsctl_list(argc, echo); break;
    case VdsctlCommand::ListTargets: text = vds::run_vdsctl_list_targets(argc, echo); break;
    case VdsctlCommand::Trace: text = vds::run_vdsctl_trace(argc, argv.data(), echo); break;
    }
  } catch (const std::exception &error) {
    text = std::string("error: ") + error.what();
  }
  const std::size_t size = std::min(cap, text.size());
  std::memcpy(out, text.data(), size);
  return size;
}

std::size_t cpp_ctl_usage(char *out, std::size_t cap) {
  const std::string text = vds::vdsctl_usage("1.2", "2026");
  const std::size_t size = std::min(cap, text.size());
  std::memcpy(out, text.data(), size);
  return size;
}

// -1 none, else the ControllerProfile value.
int cpp_modalias(const char *text, std::size_t n) {
  const auto profile = vds::controller_profile_from_modalias({text, n});
  return profile ? static_cast<int>(*profile) : -1;
}
}
