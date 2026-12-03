/* SPDX-License-Identifier: GPL-2.0-or-later */
/** @file Public Asterisk declarations used only by the Rust host boundary. */
#include <asterisk.h>
#include <asterisk/abstract_jb.h>
#include <asterisk/app.h>
#include <asterisk/astobj2.h>
#include <asterisk/audiohook.h>
#include <asterisk/causes.h>
#include <asterisk/channel.h>
#include <asterisk/cli.h>
#include <asterisk/datastore.h>
#include <asterisk/dsp.h>
#include <asterisk/format.h>
#include <asterisk/format_cache.h>
#include <asterisk/format_cap.h>
#include <asterisk/frame.h>
#include <asterisk/framehook.h>
#include <asterisk/logger.h>
#include <asterisk/module.h>
#include <asterisk/musiconhold.h>
#include <asterisk/paths.h>
#include <asterisk/sem.h>
#include <asterisk/taskprocessor.h>
#include <asterisk/timing.h>
#include <asterisk/utils.h>
