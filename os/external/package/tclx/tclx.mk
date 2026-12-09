################################################################################
#
# tclx
#
################################################################################

# Tag v8.6.3
TCLX_VERSION = 6320ab951ef78dd7c3aeedb6a5a8d2ae9f3e4728
TCLX_SITE = $(call github,flightaware,tclx,$(TCLX_VERSION))
TCLX_LICENSE = BSD-like
TCLX_LICENSE_FILES = license.terms
TCLX_DEPENDENCIES = tcl host-autoconf
# The repository has no configure script. Plain autoconf (not autoreconf)
# keeps aclocal.m4, which pulls in the TEA macros from tclconfig/.
# On Linux times() returns elapsed real time; the test cannot run when
# cross-compiling, so answer it.
define TCLX_RUN_AUTOCONF
	$(SED) 's/\[AC_MSG_ERROR(cross-compiling not supported)\]/[AC_MSG_RESULT(elapsed real time (Linux))]/' $(@D)/configure.in
	cd $(@D) && $(AUTOCONF)
endef
TCLX_PRE_CONFIGURE_HOOKS += TCLX_RUN_AUTOCONF
TCLX_CONF_OPTS = \
	--with-tcl=$(BUILD_DIR)/tcl-$(TCL_VERSION)/unix \
	--with-tclinclude=$(BUILD_DIR)/tcl-$(TCL_VERSION)/generic \
	--enable-threads \
	--disable-rpath

# Only the library: the help files need a tclsh that runs on the build host.
TCLX_MAKE_OPTS = binaries
TCLX_INSTALL_TARGET_OPTS = DESTDIR=$(TARGET_DIR) install-binaries

$(eval $(autotools-package))
