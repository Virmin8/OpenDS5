// SPDX-License-Identifier: AGPL-3.0-only
#pragma once
#include "vds_companion.hh"
#include "vds_log.hh"
using namespace vds;
struct Core {
  CompanionRuntime runtime;
  CompanionInputState input;
  Logger logger;
  std::string db, log;
  std::uint32_t trace = 0;
  bool reload = false;
};

