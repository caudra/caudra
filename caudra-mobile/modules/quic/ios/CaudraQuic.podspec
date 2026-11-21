Pod::Spec.new do |s|
  s.name           = 'CaudraQuic'
  s.version        = '0.1.0'
  s.summary        = 'WebSockets over HTTP/3 for Caudra'
  s.description    = 'Sockets to caudra connect addresses over QUIC, from the caudra-mobile-transport Rust library'
  s.license        = 'UNLICENSED'
  s.author         = 'Caudra'
  s.homepage       = 'https://caudra.ai'
  s.platforms      = { :ios => '16.4' }
  s.swift_version  = '5.9'
  s.source         = { git: '' }
  s.static_framework = true

  s.dependency 'ExpoModulesCore'

  # `make mobile-ios-transport` writes the UniFFI bindings and the XCFramework here.
  s.source_files = '*.swift', 'generated/*.swift'
  s.vendored_frameworks = 'generated/CaudraMobileTransport.xcframework'
  s.pod_target_xcconfig = {
    'DEFINES_MODULE' => 'YES',
    'SWIFT_COMPILATION_MODE' => 'wholemodule'
  }
end
