project('hello-c', 'c', default_options: ['c_std=gnu23', 'warning_level=3'])
flex = find_program('flex')
bison = find_program('bison')
scanner = custom_target(input: 'scan.l', output: 'scan.c',
                        command: [flex, '-o', '@OUTPUT@', '@INPUT@'])
parser = custom_target(input: 'parse.y', output: ['parse.c', 'parse.h'],
                       command: [bison, '-d', '-o', '@OUTPUT0@', '@INPUT@'])
executable('hello-c', scanner, parser)
