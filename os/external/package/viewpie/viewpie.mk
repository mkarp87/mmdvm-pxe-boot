################################################################################
#
# viewpie (collected by fetch.sh)
#
################################################################################

VIEWPIE_VERSION = local
VIEWPIE_SITE_METHOD = local
VIEWPIE_SITE = $(BR2_EXTERNAL_DMRBOOT_PATH)/package/viewpie
VIEWPIE_LICENSE = GPL-3.0-or-later (viewpie), see Debian packages for the libraries
VIEWPIE_DIR_IN = $(call qstrip,$(BR2_PACKAGE_VIEWPIE_DIR))

define VIEWPIE_INSTALL_TARGET_CMDS
	test -x "$(VIEWPIE_DIR_IN)/viewpie" || { echo "viewpie: run fetch.sh first (builder-entrypoint.sh does)"; exit 1; }
	rm -rf $(TARGET_DIR)/opt/viewpie
	mkdir -p $(TARGET_DIR)/opt/viewpie
	cp -a $(VIEWPIE_DIR_IN)/. $(TARGET_DIR)/opt/viewpie/
	$(INSTALL) -D -m 0755 $(@D)/run.sh $(TARGET_DIR)/usr/bin/viewpie
endef

$(eval $(generic-package))
