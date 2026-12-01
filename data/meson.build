bindir = join_paths(get_option('prefix'), get_option('bindir'))
hwdb_path = join_paths(get_option('prefix'), get_option('datadir'), meson.project_name(), 'hw.db')

if get_option('flatpak') == true
  desktop_exec = 'missioncenter'
elif get_option('prefix') == '/usr'
  desktop_exec = join_paths(bindir, 'missioncenter')
else
  desktop_exec = 'env PATH=' + bindir + ':/usr/local/bin:/usr/bin:/bin MC_MAGPIE_HW_DB=' + hwdb_path + ' ' + join_paths(bindir, 'missioncenter')
endif

desktop_conf = configuration_data()
desktop_conf.set('EXEC', desktop_exec)

desktop_in = configure_file(
          input: 'io.missioncenter.MissionCenter.desktop.in',
         output: 'io.missioncenter.MissionCenter.desktop.configured.in',
  configuration: desktop_conf,
)

desktop_file = i18n.merge_file(
        input: desktop_in,
       output: 'io.missioncenter.MissionCenter.desktop',
         type: 'desktop',
       po_dir: '../po',
      install: true,
  install_dir: join_paths(get_option('datadir'), 'applications')
)

desktop_utils = find_program('desktop-file-validate', required: false)
if desktop_utils.found()
  test('Validate desktop file', desktop_utils, args: [desktop_file])
endif

appstream_file = i18n.merge_file(
        input: 'io.missioncenter.MissionCenter.metainfo.xml.in',
       output: 'io.missioncenter.MissionCenter.metainfo.xml',
       po_dir: '../po',
      install: true,
  install_dir: join_paths(get_option('datadir'), 'metainfo')
)

install_data('io.missioncenter.MissionCenter.gschema.xml',
  install_dir: join_paths(get_option('datadir'), 'glib-2.0/schemas')
)

compile_schemas = find_program('glib-compile-schemas', required: false)
if compile_schemas.found()
  test('Validate schema file',
       compile_schemas,
       args: ['--strict', '--dry-run', meson.current_source_dir()])
endif

subdir('icons')
