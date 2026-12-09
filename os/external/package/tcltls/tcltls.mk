################################################################################
#
# tcltls (source from FlightAware's Debian rebuild repository)
#
################################################################################

TCLTLS_VERSION = 1.7.22
TCLTLS_SOURCE = tcltls_$(TCLTLS_VERSION).orig.tar.gz
TCLTLS_SITE = https://github.com/flightaware/tcltls-rebuild/raw/210505e4c3292aa7b8ef5e0887ba2f32b2eb4cc7
TCLTLS_LICENSE = TCL
TCLTLS_LICENSE_FILES = license.terms
TCLTLS_DEPENDENCIES = tcl openssl host-pkgconf
# The configure test for "how to make a shared object" links an executable
# against an undefined symbol, which fails with Buildroot's flags; answer it.
TCLTLS_CONF_ENV = SHOBJFLAGS="-fPIC" SHOBJCPPFLAGS="-DPIC" SHOBJLDFLAGS="-shared"
# tclConfig.sh names the target's /usr/include and /usr/lib, which the
# cross compiler refuses; use a copy without them.
define TCLTLS_TCLCONFIG
	mkdir -p $(@D)/tclcfg
	sed -e "s|-I/usr/include||g" -e "s|-L/usr/lib ||g" \
		$(BUILD_DIR)/tcl-$(TCL_VERSION)/unix/tclConfig.sh > $(@D)/tclcfg/tclConfig.sh
endef
TCLTLS_PRE_CONFIGURE_HOOKS += TCLTLS_TCLCONFIG
TCLTLS_CONF_OPTS = \
	--with-tcl=$(@D)/tclcfg \
	--with-tclinclude=$(BUILD_DIR)/tcl-$(TCL_VERSION)/generic \
	--with-ssl=openssl \
	--enable-deterministic \
	--disable-sslv2 --disable-sslv3 --disable-tlsv1.0 --disable-tlsv1.1 \
	--disable-rpath

$(eval $(autotools-package))
