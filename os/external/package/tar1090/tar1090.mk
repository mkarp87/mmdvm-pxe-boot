################################################################################
#
# tar1090 (web pages only; readsb writes the JSON it reads)
#
################################################################################

TAR1090_VERSION = 9e1b6a48dcb7c4104f3f967f808df45e8f53d44c
TAR1090_SITE = $(call github,wiedehopf,tar1090,$(TAR1090_VERSION))
TAR1090_LICENSE = GPL-2.0+
TAR1090_LICENSE_FILES = LICENSE
# Aircraft types, registrations and operators.
TAR1090_DB_VERSION = e87ccf804c817c67adad09e854e20c8b706effe8
TAR1090_DB_TARBALL = tar1090-db-$(TAR1090_DB_VERSION).tar.gz
TAR1090_EXTRA_DOWNLOADS = https://github.com/wiedehopf/tar1090-db/archive/$(TAR1090_DB_VERSION)/$(TAR1090_DB_TARBALL)

TAR1090_DIR_ON_PI = /usr/share/tar1090

define TAR1090_INSTALL_TARGET_CMDS
	rm -rf $(TARGET_DIR)$(TAR1090_DIR_ON_PI)
	mkdir -p $(TARGET_DIR)$(TAR1090_DIR_ON_PI)/db
	cp -a $(@D)/html/. $(TARGET_DIR)$(TAR1090_DIR_ON_PI)/
	$(call suitable-extractor,$(TAR1090_DB_TARBALL)) $(TAR1090_DL_DIR)/$(TAR1090_DB_TARBALL) | \
		$(TAR) -x -f - --strip-components=2 -C $(TARGET_DIR)$(TAR1090_DIR_ON_PI)/db \
		--wildcards '*/db/*'
	$(SED) 's/let databaseFolder = .*;/let databaseFolder = "db";/' \
		$(TARGET_DIR)$(TAR1090_DIR_ON_PI)/index.html
	echo '{ "tar1090Version": "$(TAR1090_VERSION)", "databaseVersion": "$(TAR1090_DB_VERSION)" }' \
		> $(TARGET_DIR)$(TAR1090_DIR_ON_PI)/version.json
	ln -sfn /run/dmrboot/readsb $(TARGET_DIR)$(TAR1090_DIR_ON_PI)/data
endef

$(eval $(generic-package))
